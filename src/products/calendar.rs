//! dws `calendar` 产品：日程、参会人、会议室、闲忙、附件、日历本、访问权限。
//!
//! 移植自 dws：
//! - `internal/helpers/calendar.go`：原子命令（`calendar event|attendee|room|busy|attachment|book|acl ...`），
//!   参数原样透传给 MCP，返回服务端原始 JSON（含 dws 在 CLI 层做的过滤 / 排序 / hint 注入）。
//! - `internal/shortcut/calendar/*.go` + `internal/shortcut/calendarcompat`：快捷命令（`calendar +xxx`），
//!   严格校验响应、投影成稳定字段，写操作写后读回验证。
//!
//! 每个方法的文档注释第一行标了对应的 dws 命令。读操作走 [`DingTalkBot::read`]（不受 dry_run 影响），
//! 写操作走 [`DingTalkBot::write`]（受 dry_run 控制、写日志）。
//!
//! 时间：dws 默认值（“今天”、“当前时间起 1 小时”）用的是 CLI 本机时区，这里固定按东八区计算；
//! 不带时区的时间串按 Asia/Shanghai 解释（与 dws `ParseISOTimeToMillis` 一致）。
use chrono::{DateTime, Duration, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};

const P: &str = "calendar";
const OP_DETAIL: &str = "calendar/get_calendar_detail";
const OP_PARTICIPANTS: &str = "calendar/get_calendar_participants";
const OP_EVENTS: &str = "calendar/list_calendar_events";

/// 企业未开通钉钉会议室时（errorCode 400056）给出的提示，与 dws `meetingRoomDisabledHint` 一致。
const MEETING_ROOM_DISABLED_HINT: &str = "当前企业使用的企业自建会议室系统，无法使用dws会议室相关能力（如 dws calendar room search / list-groups ）。请前往客户端中手动完成预订";

const RECURRENCE_INCOMPLETE: &str = "CLI 的 --recurrence-* 系列不是彼此独立的参数。\n\
- 创建/修改周期日程时，必须一次性提供**完整**的循环规则（pattern + range），至少包含 --recurrence-type、--recurrence-interval(>0) 与 --recurrence-range-type；\n\
- 修改已有周期日程的任意一个循环字段时，也必须重新提供全部循环字段，否则规则会被覆盖成不完整状态；\n\
- 完整示例：--recurrence-type daily --recurrence-interval 1 --recurrence-range-type numbered --recurrence-count 10";

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// 循环规则（dws `--recurrence-*` 系列，组装成 MCP `recurrence: {pattern, range}`）。
/// 一旦提供就必须完整：至少 `pattern_type`、`interval`(>0)、`range_type`。
#[derive(Debug, Clone, Default)]
pub struct CalendarRecurrence {
    /// 循环类型：`daily` | `weekly` | `absoluteMonthly` | `relativeMonthly` | `absoluteYearly`
    pub pattern_type: String,
    /// 循环间隔（>0）
    pub interval: i64,
    /// 周几，逗号分隔：`sunday,monday,...`（weekly / relativeMonthly 必填）
    pub days_of_week: Option<String>,
    /// 每月第几天（absoluteMonthly / absoluteYearly 必填）
    pub day_of_month: Option<i64>,
    /// 每月第几周：`first|second|third|fourth|last`（relativeMonthly 必填）
    pub index: Option<String>,
    /// 一周起始日（默认 sunday）
    pub first_day_of_week: Option<String>,
    /// 循环范围：`noEnd` | `endDate` | `numbered`
    pub range_type: String,
    /// 循环结束时间（range_type=endDate 必填），任意 dws 支持的时间格式
    pub end_date: Option<String>,
    /// 循环次数（range_type=numbered 必填，>0）
    pub count: Option<i64>,
}

/// `calendar_event_list` 选项（dws `calendar event list`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarEventListOptions {
    /// 开始时间，省略 = 今天 00:00:00（东八区）
    pub start: Option<String>,
    /// 结束时间，省略 = 今天 23:59:59（东八区）
    pub end: Option<String>,
    /// 日历 ID（默认 primary 主日历）
    pub calendar_id: Option<String>,
    /// 分页游标（上一次返回的 nextCursor）
    pub cursor: Option<String>,
    /// 每页条数（>0 才发送；服务端默认 100，最大 100）
    pub limit: Option<i64>,
}

/// `calendar_event_instances` 选项（dws `calendar event instances`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarEventInstancesOptions {
    /// 循环日程（SeriesMaster）的 eventId，必填
    pub id: String,
    /// 开始时间，省略 = 今天 00:00:00
    pub start: Option<String>,
    /// 结束时间，省略 = 今天 23:59:59
    pub end: Option<String>,
    /// 日历 ID
    pub calendar_id: Option<String>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 每页条数（>0 才发送）
    pub limit: Option<i64>,
}

/// `calendar_event_create` 选项（dws `calendar event create`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarEventCreateOptions {
    /// 标题（必填，最多 2048 字符）
    pub title: String,
    /// 开始时间（必填；全天为 yyyy-MM-dd，否则 ISO-8601）
    pub start: String,
    /// 结束时间（必填；全天为 yyyy-MM-dd 且不包含当天）
    pub end: String,
    /// IANA 时区，如 Asia/Shanghai
    pub timezone: Option<String>,
    /// 描述（最多 5000 字符）
    pub desc: Option<String>,
    /// 参会人 userId（组织者自动加入，无需传）
    pub attendees: Vec<String>,
    /// 参会人 openDingTalkId
    pub open_dingtalk_ids: Vec<String>,
    /// 会议室 roomId（来自 `calendar_room_search`）
    pub rooms: Vec<String>,
    /// 循环规则
    pub recurrence: Option<CalendarRecurrence>,
    /// HTML 富文本描述
    pub rich_text_desc: Option<String>,
    /// 地点（纯文本，不等于预订会议室）
    pub location: Option<String>,
    /// 忙闲：`busy`（默认）| `free`
    pub free_busy: Option<String>,
    /// 日历 ID（默认 primary）
    pub calendar_id: Option<String>,
    /// 提前提醒分钟数，如 `[5, 10, 15]`；非正数会被忽略；None = 服务端默认 15 分钟
    pub remind_minutes: Option<Vec<i64>>,
    /// 全天日程；Some 时 start/end 按全天/定时格式严格校验
    pub is_all_day: Option<bool>,
    /// 是否添加视频会议；None = 服务端默认（添加）
    pub add_online_meeting: Option<bool>,
}

/// `calendar_event_update` 选项（dws `calendar event update`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarEventUpdateOptions {
    /// 日程 ID（必填）
    pub id: String,
    /// 新标题
    pub title: Option<String>,
    /// 新开始时间
    pub start: Option<String>,
    /// 新结束时间
    pub end: Option<String>,
    /// 新描述
    pub desc: Option<String>,
    /// IANA 时区
    pub timezone: Option<String>,
    /// 循环规则（必须完整重传）
    pub recurrence: Option<CalendarRecurrence>,
    /// HTML 富文本描述
    pub rich_text_desc: Option<String>,
    /// 地点
    pub location: Option<String>,
    /// 忙闲：`busy` | `free`
    pub free_busy: Option<String>,
    /// 日历 ID
    pub calendar_id: Option<String>,
    /// 全天状态；Some 时必须同时给 start/end
    pub is_all_day: Option<bool>,
    /// true = 重新添加并覆盖视频会议；false = 不创建、保留已有；None = 不发送
    pub add_online_meeting: Option<bool>,
}

/// `calendar_event_suggest` 选项（dws `calendar event suggest`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarEventSuggestOptions {
    /// 推荐范围开始（原样透传）
    pub start: Option<String>,
    /// 推荐范围结束（原样透传）
    pub end: Option<String>,
    /// IANA 时区
    pub timezone: Option<String>,
    /// 参会人 userId
    pub users: Vec<String>,
    /// 时长分钟数（服务端默认 30）
    pub duration: Option<u32>,
}

/// `calendar_room_search` 选项（dws `calendar room search`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarRoomSearchOptions {
    /// 会议室名称（只传名称、不传时间 = 按名称搜索，不检查可用性）
    pub room_name: Option<String>,
    /// 开始时间；省略 = 当前时间 +1 分钟；早于当前时间会被修正为 +1 分钟
    pub start: Option<String>,
    /// 结束时间；省略 = 当前时间 +1 小时；早于当前时间报错
    pub end: Option<String>,
    /// 仅查空闲会议室（`needAvailable`）
    pub available: bool,
    /// 会议室分组 ID
    pub group_id: Option<String>,
    /// 页大小（服务端默认 100）
    pub limit: Option<u32>,
    /// 页码（从 0 开始）
    pub page: Option<u32>,
}

/// `calendar_busy_search` 选项（dws `calendar busy search`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarBusySearchOptions {
    /// 用户 userId（与 rooms 至少其一）
    pub users: Vec<String>,
    /// 会议室 roomId（与 users 至少其一）
    pub rooms: Vec<String>,
    /// 开始时间（必填）
    pub start: String,
    /// 结束时间（必填）
    pub end: String,
}

/// `calendar_agenda` 选项（dws `calendar +agenda`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarAgendaOptions {
    /// 开始时间 RFC3339，省略 = 今天 00:00
    pub start: Option<String>,
    /// 结束时间 RFC3339，省略 = 今天 23:59:59
    pub end: Option<String>,
    /// 日历 ID
    pub calendar_id: Option<String>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 每页条数 1-100
    pub limit: Option<i64>,
}

/// `calendar_create` 选项（dws `calendar +create`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarCreateOptions {
    /// 标题（必填，最多 2048 字符）
    pub title: String,
    /// 开始时间 RFC3339（必填）
    pub start: String,
    /// 结束时间 RFC3339（必填，晚于 start）
    pub end: String,
    /// 描述（最多 5000 字符）
    pub desc: Option<String>,
    /// 参会人 userId（最多 500 个，自动去重）
    pub attendees: Vec<String>,
    /// 会议室 roomId
    pub rooms: Vec<String>,
    /// IANA 时区
    pub timezone: Option<String>,
    /// 地点
    pub location: Option<String>,
    /// 忙闲：`busy` | `free`
    pub free_busy: Option<String>,
    /// 日历 ID
    pub calendar_id: Option<String>,
}

/// `calendar_update` 选项（dws `calendar +update`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarUpdateOptions {
    /// 日程 eventId（必填）
    pub event: String,
    /// 新标题
    pub title: Option<String>,
    /// 新描述
    pub desc: Option<String>,
    /// 新开始时间 RFC3339（必须与 end 同时给）
    pub start: Option<String>,
    /// 新结束时间 RFC3339
    pub end: Option<String>,
    /// IANA 时区
    pub timezone: Option<String>,
    /// 新地点
    pub location: Option<String>,
    /// 忙闲：`busy` | `free`
    pub free_busy: Option<String>,
    /// 新增参会人 userId
    pub add_attendees: Vec<String>,
    /// 移除参会人 userId
    pub remove_attendees: Vec<String>,
    /// 日历 ID
    pub calendar_id: Option<String>,
}

/// `calendar_search_event` 选项（dws `calendar +search-event`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarSearchEventOptions {
    /// 标题 / 描述 / 地点关键词（必填，不区分大小写）
    pub query: String,
    /// 开始时间 RFC3339，默认今天 00:00
    pub start: Option<String>,
    /// 结束时间 RFC3339，默认今天 23:59:59
    pub end: Option<String>,
    /// 日历 ID
    pub calendar_id: Option<String>,
    /// 上一页 nextCursor
    pub cursor: Option<String>,
    /// 单页条数 1-100（默认 100）
    pub limit: Option<i64>,
}

/// `calendar_suggestion` 选项（dws `calendar +suggestion`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarSuggestionOptions {
    /// 参与者 userId（必填，自动去重）
    pub users: Vec<String>,
    /// 会议时长分钟数 1-1440（默认 30）
    pub duration: Option<i64>,
    /// 推荐范围开始 RFC3339（与 end 同时给）
    pub start: Option<String>,
    /// 推荐范围结束 RFC3339
    pub end: Option<String>,
    /// IANA 时区
    pub timezone: Option<String>,
}

/// `calendar_room_find` 选项（dws `calendar +room-find`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarRoomFindOptions {
    /// 开始时间 RFC3339，默认当前时间 +1 分钟
    pub start: Option<String>,
    /// 结束时间 RFC3339，默认当前时间 +1 小时
    pub end: Option<String>,
    /// 仅返回可用会议室（`needAvailable`）
    pub available: bool,
    /// 会议室分组 ID
    pub group_id: Option<String>,
    /// 会议室名称过滤
    pub room_name: Option<String>,
    /// 每页条数 1-100（默认 20）
    pub limit: Option<i64>,
    /// 页码，从 0 开始（默认 0）
    pub page: Option<i64>,
}

/// `calendar_freebusy` 选项（dws `calendar +freebusy`）。
#[derive(Debug, Clone, Default)]
pub struct CalendarFreebusyOptions {
    /// 用户 userId（与 rooms 至少其一）
    pub users: Vec<String>,
    /// 会议室 roomId
    pub rooms: Vec<String>,
    /// 开始时间 RFC3339（必填）
    pub start: String,
    /// 结束时间 RFC3339（必填）
    pub end: String,
}

/* ------------------------------------------------------------------ */
/* 通用小工具                                                          */
/* ------------------------------------------------------------------ */

type Step<T> = Result<T, Box<ApiResult>>;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return *r,
        }
    };
}

fn cst() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

fn rfc3339_cst(t: DateTime<Utc>) -> String {
    t.with_timezone(&cst())
        .format("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

fn ms_rfc3339_cst(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(rfc3339_cst)
        .unwrap_or_default()
}

/// 今天（东八区）00:00:00 与 23:59:59 的毫秒时间戳。
fn today_bounds() -> (i64, i64) {
    let d = Utc::now().with_timezone(&cst()).date_naive();
    let at = |h, m, s| {
        cst()
            .from_local_datetime(&d.and_hms_opt(h, m, s).unwrap())
            .unwrap()
            .timestamp_millis()
    };
    (at(0, 0, 0), at(23, 59, 59))
}

fn today_bounds_rfc3339() -> (String, String) {
    let (s, e) = today_bounds();
    (ms_rfc3339_cst(s), ms_rfc3339_cst(e))
}

fn non_empty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

/// dws `cmdutil.ParseISOTimeToMillis`：RFC3339 / 无时区（按东八区）/ 日期 / 13 位毫秒 / 10 位秒。
fn parse_iso_ms(flag: &str, value: &str) -> DtResult<i64> {
    let v = value.trim().trim_matches(|c| c == '"' || c == '\'');
    if v.is_empty() {
        return Err(DtError::validation(format!(
            "flag --{flag} is required\n  hint: example: 2026-03-10T14:00:00+08:00"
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
    if let Ok(t) = DateTime::parse_from_rfc3339(v) {
        return Ok(t.timestamp_millis());
    }
    for layout in ["%Y-%m-%dT%H:%M:%S%:z", "%Y-%m-%dT%H:%M:%SZ"] {
        if let Ok(t) = DateTime::parse_from_str(v, layout) {
            return Ok(t.timestamp_millis());
        }
    }
    if let Ok(t) = NaiveDateTime::parse_from_str(v, "%Y-%m-%dT%H:%M:%SZ") {
        return Ok(cst().from_local_datetime(&t).unwrap().timestamp_millis());
    }
    for layout in [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Ok(t) = NaiveDateTime::parse_from_str(v, layout) {
            return Ok(cst().from_local_datetime(&t).unwrap().timestamp_millis());
        }
    }
    for layout in ["%Y-%m-%d", "%Y/%m/%d", "%Y%m%d"] {
        if let Ok(d) = NaiveDate::parse_from_str(v, layout) {
            let t = d.and_hms_opt(0, 0, 0).unwrap();
            return Ok(cst().from_local_datetime(&t).unwrap().timestamp_millis());
        }
    }
    Err(DtError::validation(format!(
        "cannot parse time for --{flag} (input: {v:?})\n  hint: supported formats: 2026-03-23T14:00:00+08:00, 2026-03-23 14:00:00, 2026-03-23"
    )))
}

/// dws `cmdutil.ValidateTimeRange`。
fn validate_time_range(start: i64, end: i64) -> DtResult<()> {
    if end <= start {
        return Err(DtError::validation(
            "--end must be after --start\n  hint: swap the values or adjust the time range",
        ));
    }
    Ok(())
}

/// 快捷命令的 `parseMillis`：只接受 RFC3339。
fn parse_rfc3339_ms(field: &str, v: &str) -> Step<i64> {
    DateTime::parse_from_rfc3339(v)
        .map(|t| t.timestamp_millis())
        .map_err(|_| {
            invalidb(&format!(
                "invalid --{field} time {v:?}: expected ISO-8601 like 2026-03-10T14:00:00+08:00"
            ))
        })
}

/// 快捷命令的 `validateCalendarRange`。
fn validate_rfc_range(
    sname: &str,
    sv: &str,
    ename: &str,
    ev: &str,
) -> Step<(DateTime<FixedOffset>, DateTime<FixedOffset>)> {
    let s = DateTime::parse_from_rfc3339(sv.trim())
        .map_err(|_| invalidb(&format!("--{sname} 时间格式无效，请使用 RFC3339/ISO-8601")))?;
    let e = DateTime::parse_from_rfc3339(ev.trim())
        .map_err(|_| invalidb(&format!("--{ename} 时间格式无效，请使用 RFC3339/ISO-8601")))?;
    if e <= s {
        return Err(invalidb(&format!("--{ename} 必须晚于 --{sname}")));
    }
    Ok((s, e))
}

/// dws `parseCSVValues` 之后的 `cleanStringValues`：去空白、去引号、丢空值。
fn clean(list: &[String]) -> Vec<String> {
    list.iter()
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// dws `calendarStringList`：去空白、丢空值、去重（保持顺序）。
fn dedupe(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in list {
        let v = v.trim();
        if !v.is_empty() && !out.iter().any(|x| x == v) {
            out.push(v.to_string());
        }
    }
    out
}

fn required(v: &str, flag: &str) -> DtResult<String> {
    let v = v.trim();
    if v.is_empty() {
        return Err(DtError::validation(format!("flag --{flag} is required")));
    }
    Ok(v.to_string())
}

fn dt_err(e: DtError) -> Box<ApiResult> {
    Box::new(ApiResult::err(&e))
}

fn invalidb(msg: &str) -> Box<ApiResult> {
    Box::new(ApiResult::invalid(msg))
}

fn failb(op: &str, reason: &str, msg: impl Into<String>) -> Box<ApiResult> {
    Box::new(fail(op, reason, msg))
}

/// Go `fmt.Sprint` 的近似：字符串原样，null → `<nil>`，其余按 JSON。
fn go_sprint(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "<nil>".into(),
        other => other.to_string(),
    }
}

/// 快捷命令响应校验失败（dws `calendarResponseError`）。
fn fail(op: &str, reason: &str, msg: impl Into<String>) -> ApiResult {
    ApiResult {
        ok: false,
        error: Some(msg.into()),
        tool: Some(op.to_string()),
        data: Some(json!({ "operation": op, "reason": reason, "origin": "mcp",
            "failureStage": "response_validation", "retryable": false })),
        ..Default::default()
    }
}

fn reason_of(r: &ApiResult) -> Option<String> {
    r.data
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn done(tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: Some(format!("{P}/{tool}")),
        ..Default::default()
    }
}

async fn fetch(bot: &DingTalkBot, tool: &str, args: Value) -> Step<Value> {
    let r = bot.read(P, tool, args).await;
    if r.ok {
        Ok(r.data.unwrap_or(Value::Null))
    } else {
        Err(Box::new(r))
    }
}

fn is_meeting_room_disabled(r: &ApiResult) -> bool {
    let msg = r.error.clone().unwrap_or_default();
    msg.contains("所选组织不支持预定钉钉会议室")
        || msg.contains(r#""errorCode": "400056""#)
        || msg.contains(r#""errorCode":"400056""#)
        || r.error_code.as_deref() == Some("400056")
}

/// dws `withMeetingRoomDisabledHint`：会议室能力未开通时追加可操作提示。
fn with_room_hint(mut r: ApiResult) -> ApiResult {
    if !r.ok && is_meeting_room_disabled(&r) {
        let e = r.error.take().unwrap_or_default();
        r.error = Some(format!("{e}\n  hint: {MEETING_ROOM_DISABLED_HINT}"));
    }
    r
}

/// 把 hint 写进 `result`（若是对象）否则写进顶层。
fn inject_hint(data: &mut Value, hint: Value) {
    if let Some(res) = data.get_mut("result").and_then(Value::as_object_mut) {
        res.insert("hint".into(), hint);
    } else if let Some(m) = data.as_object_mut() {
        m.insert("hint".into(), hint);
    }
}

/* ------------------------------------------------------------------ */
/* 循环规则 / 提醒 / 全天与视频会议（helpers）                          */
/* ------------------------------------------------------------------ */

/// dws `buildRecurrence`。
fn build_recurrence(r: &CalendarRecurrence) -> DtResult<Value> {
    let incomplete =
        |msg: String| DtError::validation(format!("{msg}\n  hint: {RECURRENCE_INCOMPLETE}"));
    if r.pattern_type.is_empty() || r.range_type.is_empty() || r.interval <= 0 {
        return Err(incomplete(
            "recurrence 结构不完整：--recurrence-type、--recurrence-interval(>0) 与 --recurrence-range-type 必须同时提供".into(),
        ));
    }
    let pt = r.pattern_type.as_str();
    if ![
        "daily",
        "weekly",
        "absoluteMonthly",
        "relativeMonthly",
        "absoluteYearly",
    ]
    .contains(&pt)
    {
        return Err(DtError::validation(format!(
            "invalid --recurrence-type: {pt}\n  hint: 可选值: daily | weekly | absoluteMonthly | relativeMonthly | absoluteYearly"
        )));
    }
    let rt = r.range_type.as_str();
    if !["noEnd", "endDate", "numbered"].contains(&rt) {
        return Err(DtError::validation(format!(
            "invalid --recurrence-range-type: {rt}\n  hint: 可选值: noEnd(永不结束) | endDate(指定结束时间) | numbered(指定次数)"
        )));
    }
    let mut pattern = json!({ "type": pt, "interval": r.interval });
    let days = r.days_of_week.clone().unwrap_or_default();
    if !days.is_empty() {
        pattern["daysOfWeek"] = json!(days);
    }
    let dom = r.day_of_month.unwrap_or(0);
    if dom > 0 {
        pattern["dayOfMonth"] = json!(dom);
    }
    let index = r.index.clone().unwrap_or_default();
    if !index.is_empty() {
        pattern["index"] = json!(index);
    }
    if let Some(v) = non_empty(&r.first_day_of_week) {
        pattern["firstDayOfWeek"] = json!(v);
    }
    if (pt == "weekly" || pt == "relativeMonthly") && days.is_empty() {
        return Err(incomplete(format!(
            "recurrence 不完整：--recurrence-type={pt} 时必须提供 --recurrence-days-of-week\n  示例: --recurrence-days-of-week monday,wednesday,friday"
        )));
    }
    if (pt == "absoluteMonthly" || pt == "absoluteYearly") && dom <= 0 {
        return Err(incomplete(format!(
            "recurrence 不完整：--recurrence-type={pt} 时必须提供 --recurrence-day-of-month\n  示例: --recurrence-day-of-month 15"
        )));
    }
    if pt == "relativeMonthly" && index.is_empty() {
        return Err(incomplete(
            "recurrence 不完整：--recurrence-type=relativeMonthly 时必须提供 --recurrence-index\n  可选值: first | second | third | fourth | last".into(),
        ));
    }
    let mut range = json!({ "type": rt });
    match rt {
        "endDate" => {
            let Some(v) = non_empty(&r.end_date) else {
                return Err(incomplete(
                    "recurrence 不完整：--recurrence-range-type=endDate 时必须提供 --recurrence-end-date\n  示例: --recurrence-end-date 2026-12-31T23:59:59+08:00".into(),
                ));
            };
            range["endDate"] = json!(parse_iso_ms("recurrence-end-date", v)?);
        }
        "numbered" => {
            let n = r.count.unwrap_or(0);
            if n <= 0 {
                return Err(incomplete(
                    "recurrence 不完整：--recurrence-range-type=numbered 时必须提供 --recurrence-count (>0)\n  示例: --recurrence-count 10".into(),
                ));
            }
            range["numberOfOccurrences"] = json!(n);
        }
        _ => {}
    }
    Ok(json!({ "pattern": pattern, "range": range }))
}

/// dws `buildReminders`：只保留正数分钟。
fn build_reminders(mins: &[i64]) -> Value {
    Value::Array(
        mins.iter()
            .filter(|m| **m > 0)
            .map(|m| json!({ "minutes": m }))
            .collect(),
    )
}

/// dws `applyCalendarEventOptions`：显式全天 / 视频会议。
fn apply_event_options(
    args: &mut Map<String, Value>,
    is_all_day: Option<bool>,
    add_online_meeting: Option<bool>,
) -> DtResult<()> {
    if let Some(all_day) = is_all_day {
        let mut times = [0i64; 2];
        for (i, (flag, prop)) in [("start", "startDateTime"), ("end", "endDateTime")]
            .into_iter()
            .enumerate()
        {
            let value = args.get(prop).and_then(Value::as_str).unwrap_or("");
            if value.is_empty() {
                return Err(DtError::validation(format!(
                    "flag --{flag} is required when --is-all-day is explicitly provided\n  hint: 设置 --is-all-day（true 或 false）时，必须同时重新提供 --start 和 --end"
                )));
            }
            let parsed = if all_day {
                NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .ok()
                    .filter(|d| d.format("%Y-%m-%d").to_string() == value)
                    .map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis())
            } else {
                DateTime::parse_from_rfc3339(value)
                    .ok()
                    .map(|t| t.timestamp_millis())
            };
            let Some(ms) = parsed else {
                let format = if all_day {
                    "yyyy-MM-dd date"
                } else {
                    "ISO-8601 date-time with timezone"
                };
                return Err(DtError::validation(format!(
                    "--{flag} must be a valid {format} when --is-all-day={all_day}\n  hint: 全天示例 2030-01-01；定时示例 2030-01-01T09:00:00+08:00"
                )));
            };
            times[i] = ms;
        }
        if times[1] <= times[0] {
            let mut msg = "--end must be after --start".to_string();
            if all_day {
                msg.push_str(" for an all-day event (exclusive end date)");
            }
            return Err(DtError::validation(format!(
                "{msg}\n  hint: 调整起止时间；单日全天日程的结束日期应为开始日期的下一天"
            )));
        }
        args.insert("isAllDay".into(), json!(all_day));
    }
    if let Some(add) = add_online_meeting {
        args.insert("onlineMeeting".into(), json!({ "add": add }));
    }
    Ok(())
}

/* ------------------------------------------------------------------ */
/* 列表后处理（helpers：排序、过滤、searchRange）                       */
/* ------------------------------------------------------------------ */

/// dws `calendarEventSortKey`。
fn event_sort_key(e: &Value) -> i64 {
    if let Some(dt) = e
        .get("start")
        .and_then(|s| s.get("dateTime"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if let Ok(t) = DateTime::parse_from_rfc3339(dt) {
            return t.timestamp_millis();
        }
    }
    for k in ["created", "updated"] {
        if let Some(n) = e.get(k).and_then(Value::as_f64) {
            return n as i64;
        }
    }
    0
}

/// dws `callSortedCalendarEvents` 的后处理：注入 searchRange、丢掉无 id 的日程、按开始时间排序、翻页提示。
fn post_process_events(
    data: &mut Value,
    start_ms: i64,
    end_ms: i64,
    start_set: bool,
    end_set: bool,
) {
    let hint = match (start_set, end_set) {
        (false, false) => "未显式指定 --start/--end，已默认查询当天 00:00:00 ~ 23:59:59（CLI 本地时区）。如需其它区间请显式传入 --start 和 --end。",
        (false, true) => "未显式指定 --start，已默认使用当天 00:00:00（CLI 本地时区）。",
        (true, false) => "未显式指定 --end，已默认使用当天 23:59:59（CLI 本地时区）。",
        (true, true) => "本次查询范围由调用方显式指定。",
    };
    let range = json!({ "startTimeISO": ms_rfc3339_cst(start_ms), "endTimeISO": ms_rfc3339_cst(end_ms), "hint": hint });
    if let Some(res) = data.get_mut("result").and_then(Value::as_object_mut) {
        res.insert("searchRange".into(), range);
        if let Some(events) = res.get("events").and_then(Value::as_array) {
            let mut kept: Vec<Value> = events
                .iter()
                .filter(|e| {
                    e.as_object().is_some_and(|m| match m.get("id") {
                        None | Some(Value::Null) => false,
                        Some(Value::String(s)) => !s.is_empty(),
                        Some(_) => true,
                    })
                })
                .cloned()
                .collect();
            kept.sort_by_key(event_sort_key);
            res.insert("events".into(), Value::Array(kept));
        }
        if let Some(nc) = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        {
            res.insert(
                "paginationHint".into(),
                json!(format!("还有更多日程，使用 --cursor \"{nc}\" 获取下一页")),
            );
        }
    } else if let Some(m) = data.as_object_mut() {
        m.insert("searchRange".into(), range);
    }
}

/* ------------------------------------------------------------------ */
/* 严格响应校验与投影（shortcut/calendar/common.go）                     */
/* ------------------------------------------------------------------ */

/// dws `calendarContainers`：顶层 + 递归 content/result/data/event 对象（最多展开 12 层）。
fn containers(data: &Value) -> Vec<&Map<String, Value>> {
    let Some(root) = data.as_object() else {
        return Vec::new();
    };
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() && i < 12 {
        let c = out[i];
        for k in ["content", "result", "data", "event"] {
            if let Some(n) = c.get(k).and_then(Value::as_object) {
                out.push(n);
            }
        }
        i += 1;
    }
    out
}

use crate::products::common::first_str;

fn nested_str(data: &Value, keys: &[&str]) -> String {
    for c in containers(data) {
        let v = first_str(c, keys);
        if !v.is_empty() {
            return v;
        }
    }
    String::new()
}

/// dws `requireCalendarResponse`。
fn require_response(data: &Value, op: &str) -> Step<()> {
    if data.as_object().is_none_or(|m| m.is_empty()) {
        return Err(failb(
            op,
            "empty_tool_response",
            "服务返回空响应，无法证明操作成功或结果确实为空",
        ));
    }
    for c in containers(data) {
        let Some(v) = c.get("success") else { continue };
        let Some(ok) = v.as_bool() else {
            return Err(failb(
                op,
                "malformed_success",
                "响应 success 字段不是布尔值",
            ));
        };
        if !ok {
            let mut msg = first_str(c, &["errorMsg", "errorMessage", "message", "error"]);
            if msg.is_empty() {
                msg = "服务明确返回 success=false".into();
            }
            return Err(failb(op, "remote_failure", msg));
        }
    }
    Ok(())
}

/// dws `requireCalendarWriteResponse`：必须出现 success=true。
fn require_write_response(data: &Value, op: &str) -> Step<()> {
    require_response(data, op)?;
    if containers(data)
        .iter()
        .any(|c| c.get("success").and_then(Value::as_bool) == Some(true))
    {
        return Ok(());
    }
    Err(failb(
        op,
        "missing_terminal_success",
        "写操作响应没有 success=true 终态证据；远端效果未知",
    ))
}

fn only_envelope(m: &Map<String, Value>) -> bool {
    m.keys().all(|k| {
        matches!(
            k.as_str(),
            "success" | "result" | "data" | "content" | "message" | "errorMsg" | "errorMessage"
        )
    })
}

/// dws `requireCalendarObject`：取最深的非信封对象。
fn require_object(data: &Value, op: &str) -> Step<Map<String, Value>> {
    require_response(data, op)?;
    for c in containers(data).into_iter().rev() {
        if c.is_empty() || only_envelope(c) {
            continue;
        }
        return Ok(c.clone());
    }
    Err(failb(
        op,
        "missing_business_result",
        "响应没有可验证的业务对象",
    ))
}

fn has_non_empty_cursor(c: &Map<String, Value>) -> bool {
    ["nextCursor", "nextToken", "pageToken"]
        .iter()
        .any(|k| match c.get(*k) {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        })
}

/// dws `calendarcompat.NormalizeTerminalEmptyEvents`：旧版空页占位对象（四个 null 字段）视为空数组。
fn normalize_terminal_empty_events(items: Vec<Value>, c: &Map<String, Value>) -> Vec<Value> {
    if items.len() != 1 {
        return items;
    }
    if c.get("hasMore").and_then(Value::as_bool) != Some(false) || has_non_empty_cursor(c) {
        return items;
    }
    let known = ["attendees", "categories", "meetingRooms", "reminders"];
    let is_placeholder = items[0].as_object().is_some_and(|m| {
        m.len() == known.len()
            && m.iter()
                .all(|(k, v)| known.contains(&k.as_str()) && v.is_null())
    });
    if is_placeholder {
        Vec::new()
    } else {
        items
    }
}

fn validate_items(items: &[Value], op: &str, key: &str) -> Step<()> {
    for (i, it) in items.iter().enumerate() {
        if it.as_object().is_none_or(|m| m.is_empty()) {
            return Err(failb(
                op,
                "malformed_collection_item",
                format!("响应 {key}[{i}] 不是非空对象"),
            ));
        }
    }
    Ok(())
}

/// dws `requireCalendarCollection`：返回 (数组, 所在容器)。
fn require_collection(
    data: &Value,
    op: &str,
    keys: &[&str],
) -> Step<(Vec<Value>, Map<String, Value>)> {
    require_response(data, op)?;
    for c in containers(data) {
        for key in keys {
            let Some(v) = c.get(*key) else { continue };
            let Some(arr) = v.as_array() else {
                return Err(failb(
                    op,
                    "malformed_collection",
                    format!("响应 {key} 字段不是数组"),
                ));
            };
            let mut items = arr.clone();
            if *key == "events" {
                items = normalize_terminal_empty_events(items, c);
            }
            validate_items(&items, op, key)?;
            return Ok((items, c.clone()));
        }
    }
    let root = data.as_object().cloned().unwrap_or_default();
    for wrapper in ["result", "data"] {
        if let Some(arr) = root.get(wrapper).and_then(Value::as_array) {
            validate_items(arr, op, wrapper)?;
            return Ok((arr.clone(), root.clone()));
        }
    }
    Err(failb(
        op,
        "missing_collection",
        "响应缺少声明的业务数组；不能把缺字段、内部错误或协议漂移投影成空结果",
    ))
}

fn empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        _ => false,
    }
}

type Aliases<'a> = &'a [(&'a str, &'a [&'a str])];

/// dws `projectCalendarRows`：按别名取字段，requiredAny 至少一个非空。
fn project_rows(
    items: &[Value],
    op: &str,
    aliases: Aliases,
    required_any: &[&str],
) -> Step<Vec<Value>> {
    let mut rows = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let src = it.as_object().cloned().unwrap_or_default();
        let mut row = Map::new();
        for (canon, cands) in aliases {
            for c in *cands {
                if let Some(v) = src.get(*c).filter(|v| !v.is_null()) {
                    row.insert((*canon).to_string(), v.clone());
                    break;
                }
            }
        }
        let mut valid = required_any.is_empty() && !row.is_empty();
        for r in required_any {
            if row.get(*r).is_some_and(|v| !empty_value(v)) {
                valid = true;
                break;
            }
        }
        if !valid {
            return Err(failb(
                op,
                "malformed_collection_item",
                format!("业务数组第 {i} 项缺少可识别的标识或时间字段"),
            ));
        }
        rows.push(Value::Object(row));
    }
    Ok(rows)
}

#[derive(Debug, Default, Clone)]
struct Page {
    known: bool,
    has_more: bool,
    next_cursor: String,
}

/// dws `calendarPagination`。
fn pagination(c: &Map<String, Value>, op: &str) -> Step<Page> {
    let mut p = Page::default();
    if let Some(raw) = c.get("hasMore") {
        let Some(b) = raw.as_bool() else {
            return Err(failb(
                op,
                "malformed_pagination",
                "响应 hasMore 字段不是布尔值",
            ));
        };
        p.known = true;
        p.has_more = b;
    }
    for k in ["nextCursor", "nextToken", "pageToken"] {
        let Some(raw) = c.get(k).filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(s) = raw.as_str() else {
            return Err(failb(
                op,
                "malformed_pagination",
                format!("响应 {k} 字段不是字符串"),
            ));
        };
        p.known = true;
        p.next_cursor = s.trim().to_string();
        break;
    }
    if p.has_more && p.next_cursor.is_empty() {
        return Err(failb(
            op,
            "missing_next_cursor",
            "服务端返回 hasMore=true 但没有可续用的 nextCursor，结果不完整",
        ));
    }
    if p.known && !p.has_more && !p.next_cursor.is_empty() {
        return Err(failb(
            op,
            "inconsistent_pagination",
            "服务端返回 hasMore=false 但仍携带非空 nextCursor",
        ));
    }
    if !p.next_cursor.is_empty() {
        p.has_more = true;
    }
    Ok(p)
}

/// dws `addCalendarPagination`（`outputCalendarPage` 的旧版 JSON 形态）。
fn add_pagination(out: &mut Value, p: &Page) {
    out["complete"] = json!(p.known && !p.has_more);
    if p.known {
        out["hasMore"] = json!(p.has_more);
    }
    if !p.next_cursor.is_empty() {
        out["nextCursor"] = json!(p.next_cursor);
    }
}

fn event_id(m: &Map<String, Value>) -> String {
    first_str(m, &["eventId", "event_id", "id"])
}

/// dws `requireCalendarEvent`。
fn require_event(data: &Value, op: &str, expected: &str) -> Step<Map<String, Value>> {
    let ev = require_object(data, op)?;
    let id = event_id(&ev);
    if id.is_empty() {
        return Err(failb(op, "missing_event_id", "日程对象缺少 id/eventId"));
    }
    if !expected.is_empty() && id != expected {
        return Err(failb(
            op,
            "event_id_mismatch",
            "日程对象 id 与请求 eventId 不一致",
        ));
    }
    Ok(ev)
}

fn normalize_event(ev: &Map<String, Value>) -> Value {
    let mut out = ev.clone();
    out.insert("eventId".into(), json!(event_id(ev)));
    Value::Object(out)
}

/// dws `calendarTimeEquivalent`。
fn time_equivalent(actual: &Value, expected: &str) -> bool {
    let Ok(want) = DateTime::parse_from_rfc3339(expected) else {
        return false;
    };
    let want_ns = want.timestamp_nanos_opt();
    let ms_eq = |ms: i64| Some(ms as i128 * 1_000_000) == want_ns.map(|n| n as i128);
    if let Some(o) = actual.as_object() {
        for k in ["dateTime", "date_time", "value", "timestamp"] {
            if let Some(n) = o.get(k) {
                return time_equivalent(n, expected);
            }
        }
    }
    match actual {
        Value::String(s) => {
            if let Ok(t) = DateTime::parse_from_rfc3339(s.trim()) {
                return t == want;
            }
            s.trim().parse::<i64>().is_ok_and(ms_eq)
        }
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return ms_eq(i);
            }
            n.as_f64()
                .is_some_and(|f| f.is_finite() && f == f.trunc() && ms_eq(f as i64))
        }
        _ => false,
    }
}

/// dws `verifyCalendarTimeZone`。
fn verify_timezone(ev: &Map<String, Value>, expected: &Value) -> Step<()> {
    let mismatch = || {
        failb(
            OP_DETAIL,
            "readback_field_mismatch",
            "写后读回字段 timeZone 与请求不一致",
        )
    };
    let want = expected.as_str().map(str::trim).unwrap_or("");
    if want.is_empty() {
        return Err(mismatch());
    }
    let matches = |fields: Option<&Map<String, Value>>| -> (bool, bool) {
        let mut present = false;
        let mut valid = true;
        if let Some(f) = fields {
            for k in ["timeZone", "timezone", "time_zone"] {
                let Some(v) = f.get(k) else { continue };
                present = true;
                if v.as_str().map(str::trim) != Some(want) {
                    valid = false;
                }
            }
        }
        (present, valid)
    };
    let (top_present, valid) = matches(Some(ev));
    if !valid {
        return Err(mismatch());
    }
    let mut missing = false;
    for ep in ["start", "end"] {
        let (present, valid) = matches(ev.get(ep).and_then(Value::as_object));
        if !valid {
            return Err(mismatch());
        }
        if !present && !top_present {
            missing = true;
        }
    }
    if missing {
        return Err(failb(
            OP_DETAIL,
            "readback_field_missing",
            "写后读回缺少字段 timeZone",
        ));
    }
    Ok(())
}

fn freebusy_equivalent(actual: &Value, expected: &Value) -> bool {
    match (actual.as_str(), expected.as_str()) {
        (Some(a), Some(w)) => {
            let a = a.trim().to_lowercase();
            let w = w.trim().to_lowercase();
            (w == "busy" || w == "free") && a == w
        }
        _ => false,
    }
}

/// dws `verifyCalendarEvent`：读回字段与请求一致。
fn verify_event(ev: &Map<String, Value>, id: &str, requested: &Map<String, Value>) -> Step<()> {
    let got = event_id(ev);
    if got.is_empty() || got != id {
        return Err(failb(
            OP_DETAIL,
            "readback_id_mismatch",
            "写后读回的 eventId 缺失或不一致",
        ));
    }
    let aliases: &[(&str, &[&str])] = &[
        ("summary", &["summary", "title", "name"]),
        ("description", &["description", "desc"]),
        (
            "startDateTime",
            &["startDateTime", "start_time", "startTime", "start"],
        ),
        (
            "endDateTime",
            &["endDateTime", "end_time", "endTime", "end"],
        ),
        ("location", &["location", "locationName", "location_name"]),
        ("freeBusy", &["freeBusy", "free_busy"]),
    ];
    for (prop, expected) in requested {
        if prop == "timeZone" {
            verify_timezone(ev, expected)?;
            continue;
        }
        let Some((_, cands)) = aliases.iter().find(|(p, _)| p == prop) else {
            continue;
        };
        let Some(actual) = cands.iter().find_map(|c| ev.get(*c)) else {
            return Err(failb(
                OP_DETAIL,
                "readback_field_missing",
                format!("写后读回缺少字段 {prop}"),
            ));
        };
        let ok = match prop.as_str() {
            "startDateTime" | "endDateTime" => time_equivalent(actual, &go_sprint(expected)),
            "freeBusy" => freebusy_equivalent(actual, expected),
            _ => go_sprint(actual).trim() == go_sprint(expected).trim(),
        };
        if !ok {
            return Err(failb(
                OP_DETAIL,
                "readback_field_mismatch",
                format!("写后读回字段 {prop} 与请求不一致"),
            ));
        }
    }
    Ok(())
}

/// dws `attendeeListProject`。
fn attendee_project(data: &Value) -> Step<Vec<Value>> {
    let (items, _) = require_collection(
        data,
        OP_PARTICIPANTS,
        &["attendees", "participants", "items", "list"],
    )?;
    project_rows(
        &items,
        OP_PARTICIPANTS,
        &[
            (
                "displayName",
                &[
                    "displayName",
                    "display_name",
                    "name",
                    "userName",
                    "user_name",
                    "nick",
                    "nickName",
                ],
            ),
            (
                "userId",
                &[
                    "userId", "user_id", "id", "staffId", "staff_id", "unionId", "union_id",
                ],
            ),
            (
                "responseStatus",
                &[
                    "responseStatus",
                    "response_status",
                    "status",
                    "attendeeStatus",
                    "attendee_status",
                    "responseType",
                    "response",
                ],
            ),
            ("self", &["self"]),
        ],
        &["displayName", "userId"],
    )
}

/// dws `verifyCalendarAttendees`。
fn verify_attendees(rows: &[Value], added: &[String], removed: &[String]) -> Step<()> {
    let present: Vec<String> = rows
        .iter()
        .filter_map(|r| r.get("userId"))
        .map(|v| go_sprint(v).trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if added.iter().any(|id| !present.contains(id)) {
        return Err(failb(
            OP_PARTICIPANTS,
            "readback_attendee_missing",
            "写后读回未找到新增参会人",
        ));
    }
    if removed.iter().any(|id| present.contains(id)) {
        return Err(failb(
            OP_PARTICIPANTS,
            "readback_attendee_present",
            "写后读回仍包含已移除参会人",
        ));
    }
    Ok(())
}

/// dws `calendarStageError`。
fn stage_error(stage: &str, completed: &[String], cause: &ApiResult) -> ApiResult {
    let mut msg = format!("日程更新在步骤 {stage} 失败");
    if !completed.is_empty() {
        msg.push_str(&format!(
            "；此前已完成且不会自动回滚的步骤: {}",
            completed.join(",")
        ));
    }
    if let Some(e) = &cause.error {
        msg.push_str(&format!(": {e}"));
    }
    let mut r = fail("calendar/update", "partial_or_unknown_effect", msg);
    if let Some(d) = r.data.as_mut() {
        d["completedSteps"] = json!(completed);
        d["failedStage"] = json!(stage);
    }
    r
}

/// dws `calendarWriteVerificationError`：写已成功、校验未完成，附写回执。
fn verify_error(
    event_id: &str,
    completed: &[String],
    stage: &str,
    calendar_id: Option<&str>,
    reported_reason: Option<String>,
    cause: &ApiResult,
) -> ApiResult {
    let mut receipt = json!({ "eventId": event_id, "completedSteps": completed, "failedStage": stage, "verified": false });
    if let Some(c) = calendar_id {
        receipt["calendarId"] = json!(c);
    }
    let cause_msg = cause.error.clone().unwrap_or_default();
    let msg = format!(
        "日程已有成功写回执（eventId={event_id}；已完成步骤: {}），但步骤 {stage} 校验未完成：{cause_msg}",
        completed.join(",")
    );
    let mut details = json!({
        "writeReceipt": receipt,
        "hint": "请按回执 eventId 在同一日历只读核对；不要重复创建或重放整个更新。",
        "executionStarted": true,
        "retryable": false,
    });
    if let Some(r) = reason_of(cause) {
        details["verificationReason"] = json!(r);
    }
    if let Some(r) = reported_reason.or_else(|| reason_of(cause)) {
        details["reason"] = json!(r);
    }
    ApiResult {
        ok: false,
        error: Some(msg),
        error_code: cause.error_code.clone(),
        tool: cause.tool.clone(),
        data: Some(details),
        ..Default::default()
    }
}

fn check_free_busy(v: &Option<String>) -> Step<()> {
    if let Some(s) = v {
        if s != "busy" && s != "free" {
            return Err(invalidb(&format!(
                "--free-busy 取值无效: {s}（可选 busy | free）"
            )));
        }
    }
    Ok(())
}

/* ------------------------------------------------------------------ */
/* 原子命令（internal/helpers/calendar.go）                             */
/* ------------------------------------------------------------------ */

impl DingTalkBot {
    async fn calendar_sorted_events(
        &self,
        tool: &str,
        args: Map<String, Value>,
        start_set: bool,
        end_set: bool,
    ) -> ApiResult {
        let s = args.get("startTime").and_then(Value::as_i64).unwrap_or(0);
        let e = args.get("endTime").and_then(Value::as_i64).unwrap_or(0);
        let mut r = self.read(P, tool, Value::Object(args)).await;
        if r.ok {
            if let Some(d) = r.data.as_mut() {
                post_process_events(d, s, e, start_set, end_set);
            }
        }
        r
    }

    fn calendar_list_window(
        start: &Option<String>,
        end: &Option<String>,
    ) -> DtResult<(i64, i64, bool, bool)> {
        let (ds, de) = today_bounds();
        let s = match non_empty(start) {
            Some(v) => parse_iso_ms("start", v)?,
            None => ds,
        };
        let e = match non_empty(end) {
            Some(v) => parse_iso_ms("end", v)?,
            None => de,
        };
        validate_time_range(s, e)?;
        Ok((s, e, non_empty(start).is_some(), non_empty(end).is_some()))
    }

    /// 查询日程列表（dws `calendar event list`）。
    ///
    /// 不传起止时默认今天；结果里丢掉无 id 的日程、按开始时间排序，并注入 `searchRange` / `paginationHint`。
    pub async fn calendar_event_list(&self, o: CalendarEventListOptions) -> ApiResult {
        let (s, e, ss, es) = tri!(Self::calendar_list_window(&o.start, &o.end).map_err(dt_err));
        let mut args = Map::new();
        args.insert("startTime".into(), json!(s));
        args.insert("endTime".into(), json!(e));
        if let Some(v) = non_empty(&o.calendar_id) {
            args.insert("calendarId".into(), json!(v));
        }
        if let Some(v) = non_empty(&o.cursor) {
            args.insert("cursor".into(), json!(v));
        }
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            args.insert("limit".into(), json!(l));
        }
        self.calendar_sorted_events("list_calendar_events", args, ss, es)
            .await
    }

    /// 获取日程详情（dws `calendar event get`）。
    pub async fn calendar_event_get(&self, id: &str, calendar_id: Option<&str>) -> ApiResult {
        let id = tri!(required(id, "id").map_err(dt_err));
        let mut args = json!({ "eventId": id });
        if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
            args["calendarId"] = json!(c);
        }
        self.read(P, "get_calendar_detail", args).await
    }

    /// 创建日程（dws `calendar event create`）。
    pub async fn calendar_event_create(&self, o: CalendarEventCreateOptions) -> ApiResult {
        let to = json!({ "title": o.title, "start": o.start, "end": o.end });
        let args = (|| -> DtResult<Value> {
            let mut a = Map::new();
            a.insert("summary".into(), json!(required(&o.title, "title")?));
            a.insert("startDateTime".into(), json!(required(&o.start, "start")?));
            a.insert("endDateTime".into(), json!(required(&o.end, "end")?));
            if let Some(v) = non_empty(&o.timezone) {
                a.insert("timeZone".into(), json!(v));
            }
            if let Some(v) = non_empty(&o.desc) {
                a.insert("description".into(), json!(v));
            }
            let att = clean(&o.attendees);
            if !att.is_empty() {
                a.insert("attendees".into(), json!(att));
            }
            let oids = clean(&o.open_dingtalk_ids);
            if !oids.is_empty() {
                a.insert("openDingTalkIds".into(), json!(oids));
            }
            let rooms = clean(&o.rooms);
            if !rooms.is_empty() {
                a.insert("roomIds".into(), json!(rooms));
            }
            if let Some(r) = &o.recurrence {
                a.insert("recurrence".into(), build_recurrence(r)?);
            }
            if let Some(v) = non_empty(&o.rich_text_desc) {
                a.insert("richTextDescription".into(), json!(v));
            }
            if let Some(v) = non_empty(&o.location) {
                a.insert("location".into(), json!(v));
            }
            if let Some(v) = non_empty(&o.free_busy) {
                a.insert("freeBusy".into(), json!(v));
            }
            if let Some(v) = non_empty(&o.calendar_id) {
                a.insert("calendarId".into(), json!(v));
            }
            if let Some(m) = &o.remind_minutes {
                a.insert("reminders".into(), build_reminders(m));
            }
            apply_event_options(&mut a, o.is_all_day, o.add_online_meeting)?;
            Ok(Value::Object(a))
        })();
        self.write(
            WriteMeta::new("calendar event create").to(to),
            P,
            "create_calendar_event",
            args,
        )
        .await
    }

    /// 修改日程（dws `calendar event update`）。改参会人 / 会议室请用 attendee / room 命令。
    pub async fn calendar_event_update(&self, o: CalendarEventUpdateOptions) -> ApiResult {
        let to = json!({ "eventId": o.id });
        let args = (|| -> DtResult<Value> {
            let mut a = Map::new();
            a.insert("eventId".into(), json!(required(&o.id, "id")?));
            for (v, k) in [
                (&o.title, "summary"),
                (&o.start, "startDateTime"),
                (&o.end, "endDateTime"),
                (&o.desc, "description"),
                (&o.timezone, "timeZone"),
            ] {
                if let Some(v) = non_empty(v) {
                    a.insert(k.into(), json!(v));
                }
            }
            if let Some(r) = &o.recurrence {
                a.insert("recurrence".into(), build_recurrence(r)?);
            }
            for (v, k) in [
                (&o.rich_text_desc, "richTextDescription"),
                (&o.location, "location"),
                (&o.free_busy, "freeBusy"),
                (&o.calendar_id, "calendarId"),
            ] {
                if let Some(v) = non_empty(v) {
                    a.insert(k.into(), json!(v));
                }
            }
            apply_event_options(&mut a, o.is_all_day, o.add_online_meeting)?;
            Ok(Value::Object(a))
        })();
        self.write(
            WriteMeta::new("calendar event update").to(to),
            P,
            "update_calendar_event",
            args,
        )
        .await
    }

    /// 删除日程（dws `calendar event delete`）。组织者删除会通知所有参与者。
    pub async fn calendar_event_delete(&self, id: &str, calendar_id: Option<&str>) -> ApiResult {
        let args = required(id, "id").map(|id| {
            let mut a = json!({ "eventId": id });
            if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
                a["calendarId"] = json!(c);
            }
            a
        });
        self.write(
            WriteMeta::new("calendar event delete").to(json!({ "eventId": id })),
            P,
            "delete_calendar_event",
            args,
        )
        .await
    }

    /// 建议日程时间（dws `calendar event suggest`）。参数原样透传。
    pub async fn calendar_event_suggest(&self, o: CalendarEventSuggestOptions) -> ApiResult {
        let mut a = Map::new();
        if let Some(v) = non_empty(&o.start) {
            a.insert("start".into(), json!(v));
        }
        if let Some(v) = non_empty(&o.end) {
            a.insert("end".into(), json!(v));
        }
        if let Some(v) = non_empty(&o.timezone) {
            a.insert("timeZone".into(), json!(v));
        }
        let users = clean(&o.users);
        if !users.is_empty() {
            a.insert("attendeeUserIds".into(), json!(users));
        }
        if let Some(d) = o.duration {
            a.insert("durationMinutes".into(), json!(d.to_string()));
        }
        self.read(P, "list_suggested_event_times", Value::Object(a))
            .await
    }

    /// 响应日程（dws `calendar event respond`）：status 为 `needsAction|accepted|declined|tentative`。
    pub async fn calendar_event_respond(
        &self,
        id: &str,
        status: &str,
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let id = required(id, "id")?;
            let status = required(status, "status")?;
            if !["needsAction", "accepted", "declined", "tentative"].contains(&status.as_str()) {
                return Err(DtError::validation(format!(
                    "invalid --status value: {status}\n  hint: 可选值: needsAction(未操作), accepted(接受), declined(拒绝), tentative(暂定)"
                )));
            }
            let mut a = json!({ "eventId": id, "responseStatus": status });
            if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
                a["calendarId"] = json!(c);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("calendar event respond").to(json!({ "eventId": id, "status": status })),
            P,
            "respond",
            args,
        )
        .await
    }

    /// 查询循环日程的实例列表（dws `calendar event instances`）。后处理同 `calendar_event_list`。
    pub async fn calendar_event_instances(&self, o: CalendarEventInstancesOptions) -> ApiResult {
        let id = tri!(required(&o.id, "id").map_err(dt_err));
        let (s, e, ss, es) = tri!(Self::calendar_list_window(&o.start, &o.end).map_err(dt_err));
        let mut args = Map::new();
        args.insert("eventId".into(), json!(id));
        args.insert("startTime".into(), json!(s));
        args.insert("endTime".into(), json!(e));
        if let Some(v) = non_empty(&o.calendar_id) {
            args.insert("calendarId".into(), json!(v));
        }
        if let Some(v) = non_empty(&o.cursor) {
            args.insert("cursor".into(), json!(v));
        }
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            args.insert("limit".into(), json!(l));
        }
        self.calendar_sorted_events("list_event_instances", args, ss, es)
            .await
    }

    /// 获取日程分享信息（dws `calendar event share-info`）：主题、组织人、地点、入会信息。
    pub async fn calendar_event_share_info(
        &self,
        id: &str,
        calendar_id: Option<&str>,
        language: Option<&str>,
    ) -> ApiResult {
        let id = tri!(required(id, "id").map_err(dt_err));
        let mut a = json!({ "eventId": id });
        if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
            a["calendarId"] = json!(c);
        }
        if let Some(l) = language.filter(|l| !l.is_empty()) {
            a["language"] = json!(l);
        }
        self.read(P, "get_event_share_info", a).await
    }

    /// 查看参会人（dws `calendar attendee list`）：返回服务端原始响应。
    pub async fn calendar_attendee_list(
        &self,
        event: &str,
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let id = tri!(required(event, "event").map_err(dt_err));
        let mut a = json!({ "eventId": id });
        if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
            a["calendarId"] = json!(c);
        }
        self.read(P, "get_calendar_participants", a).await
    }

    /// 添加参会人（dws `calendar attendee add`）。`optional=true` 时为可选参会人。
    pub async fn calendar_attendee_add(
        &self,
        event: &str,
        attendees: &[String],
        optional: bool,
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let list = clean(attendees);
        let args = (|| -> DtResult<Value> {
            let id = required(event, "event")?;
            if list.is_empty() {
                return Err(DtError::validation("flag --attendees is required"));
            }
            let mut a = json!({ "eventId": id, "attendeesToAdd": list });
            if optional {
                a["optional"] = json!(true);
            }
            if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
                a["calendarId"] = json!(c);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("calendar attendee add")
                .to(json!({ "eventId": event, "attendees": list })),
            P,
            "add_calendar_participant",
            args,
        )
        .await
    }

    /// 移除参会人（dws `calendar attendee delete`）。
    pub async fn calendar_attendee_delete(
        &self,
        event: &str,
        attendees: &[String],
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let list = clean(attendees);
        let args = (|| -> DtResult<Value> {
            let id = required(event, "event")?;
            if list.is_empty() {
                return Err(DtError::validation("flag --attendees is required"));
            }
            let mut a = json!({ "eventId": id, "attendeesToRemove": list });
            if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
                a["calendarId"] = json!(c);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("calendar attendee delete")
                .to(json!({ "eventId": event, "attendees": list })),
            P,
            "remove_calendar_participant",
            args,
        )
        .await
    }

    /// 搜索会议室（dws `calendar room search`）。
    ///
    /// 只给 `room_name`、不给起止时间 → `search_rooms` 按名称模糊搜索（不检查可用性）；
    /// 否则 → `query_available_meeting_room` 按时间段查可用会议室（默认当前时间 +1 分钟起 1 小时，
    /// 过去的 start 自动修正为 +1 分钟，过去的 end 报错）。结果里注入 `hint`（含 `searchMode` / `searchRange`）。
    pub async fn calendar_room_search(&self, o: CalendarRoomSearchOptions) -> ApiResult {
        let room_name = o.room_name.as_deref().unwrap_or("").trim().to_string();
        let start_in = non_empty(&o.start).map(str::to_string);
        let end_in = non_empty(&o.end).map(str::to_string);
        if !room_name.is_empty() && start_in.is_none() && end_in.is_none() {
            let mut r = with_room_hint(
                self.read(P, "search_rooms", json!({ "roomName": room_name }))
                    .await,
            );
            if let Some(d) = r.data.as_mut() {
                inject_hint(
                    d,
                    json!({ "searchMode": "name-only",
                    "hint": "本次为按名称搜索，未检查会议室可用性。如需查询指定时间段内的可用会议室，请添加 --start/--end 参数。" }),
                );
            }
            return r;
        }
        let now = Utc::now();
        if let Some(e) = &end_in {
            if let Ok(t) = DateTime::parse_from_rfc3339(e) {
                if t.with_timezone(&Utc) <= now {
                    return ApiResult::invalid(
                        "--end 不能早于当前时间，无法检索过去的时间段\n  hint: 请传入一个未来的结束时间",
                    );
                }
            }
        }
        let mut corrected = false;
        let start_str = match &start_in {
            None => rfc3339_cst(now + Duration::minutes(1)),
            Some(s) => match DateTime::parse_from_rfc3339(s) {
                Ok(t) if t.with_timezone(&Utc) <= now => {
                    corrected = true;
                    rfc3339_cst(now + Duration::minutes(1))
                }
                _ => s.clone(),
            },
        };
        let end_str = end_in
            .clone()
            .unwrap_or_else(|| rfc3339_cst(now + Duration::hours(1)));
        let s = tri!(parse_iso_ms("start", &start_str).map_err(dt_err));
        let e = tri!(parse_iso_ms("end", &end_str).map_err(dt_err));
        tri!(validate_time_range(s, e).map_err(dt_err));
        let mut a = json!({ "startTime": s, "endTime": e });
        if o.available {
            a["needAvailable"] = json!(true);
        }
        if let Some(g) = non_empty(&o.group_id) {
            a["groupId"] = json!(g);
        }
        if !room_name.is_empty() {
            a["roomName"] = json!(room_name);
        }
        if let Some(l) = o.limit {
            a["pageSize"] = json!(l.to_string());
        }
        if let Some(p) = o.page {
            a["pageIndex"] = json!(p.to_string());
        }
        let mut r = with_room_hint(self.read(P, "query_available_meeting_room", a).await);
        if let Some(d) = r.data.as_mut() {
            let mut range_hint = match (start_in.is_some(), end_in.is_some()) {
                (false, false) => "未显式指定 --start/--end，已默认查询 当前时间+1分钟 起 1 小时内的会议室（CLI 本地时区）。如需其它区间请显式传入 --start 和 --end。",
                (false, true) => "未显式指定 --start，已默认使用 当前时间+1分钟（CLI 本地时区）。",
                (true, false) => "未显式指定 --end，已默认使用 当前时间+1小时（CLI 本地时区）。",
                (true, true) => "本次查询范围由调用方显式指定。",
            }
            .to_string();
            if corrected {
                range_hint.push_str("传入的 --start 早于当前时间，已自动修正为 当前时间+1分钟（API 限制：startTime 必须是未来时间）。");
            }
            inject_hint(
                d,
                json!({ "searchMode": "availability",
                    "hint": "本次为按时间段搜索可用会议室，仅返回指定时间范围内可预定的会议室。",
                    "searchRange": { "startTime": ms_rfc3339_cst(s), "endTime": ms_rfc3339_cst(e), "hint": range_hint } }),
            );
        }
        r
    }

    /// 预定会议室（dws `calendar room add`）：把会议室加入日程。
    pub async fn calendar_room_add(
        &self,
        event: &str,
        rooms: &[String],
        calendar_id: Option<&str>,
    ) -> ApiResult {
        self.calendar_room_write(
            "calendar room add",
            "add_meeting_room",
            event,
            rooms,
            calendar_id,
        )
        .await
    }

    /// 移除会议室（dws `calendar room delete`）。
    pub async fn calendar_room_delete(
        &self,
        event: &str,
        rooms: &[String],
        calendar_id: Option<&str>,
    ) -> ApiResult {
        self.calendar_room_write(
            "calendar room delete",
            "delete_meeting_room",
            event,
            rooms,
            calendar_id,
        )
        .await
    }

    async fn calendar_room_write(
        &self,
        label: &str,
        tool: &str,
        event: &str,
        rooms: &[String],
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let list = clean(rooms);
        let args = (|| -> DtResult<Value> {
            let id = required(event, "event")?;
            if list.is_empty() {
                return Err(DtError::validation("flag --rooms is required"));
            }
            let mut a = json!({ "eventId": id, "roomIds": list });
            if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
                a["calendarId"] = json!(c);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new(label).to(json!({ "eventId": event, "rooms": list })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 会议室分组列表（dws `calendar room list-groups`）。
    pub async fn calendar_room_list_groups(
        &self,
        limit: Option<u32>,
        page: Option<u32>,
    ) -> ApiResult {
        let mut a = Map::new();
        if let Some(l) = limit {
            a.insert("pageSize".into(), json!(l.to_string()));
        }
        if let Some(p) = page {
            a.insert("pageIndex".into(), json!(p.to_string()));
        }
        with_room_hint(
            self.read(P, "list_meeting_room_groups", Value::Object(a))
                .await,
        )
    }

    /// 查询用户 / 会议室闲忙（dws `calendar busy search`）：丢掉 status 为空的 scheduleItems。
    pub async fn calendar_busy_search(&self, o: CalendarBusySearchOptions) -> ApiResult {
        let users = clean(&o.users);
        let rooms = clean(&o.rooms);
        if users.is_empty() && rooms.is_empty() {
            return ApiResult::invalid(
                "--users 与 --rooms 至少指定其一\n  hint: 查询用户闲忙用 --users userId1,userId2；查询会议室闲忙用 --rooms roomId1,roomId2；两者可同时指定",
            );
        }
        let s = tri!(required(&o.start, "start")
            .and_then(|v| parse_iso_ms("start", &v))
            .map_err(dt_err));
        let e = tri!(required(&o.end, "end")
            .and_then(|v| parse_iso_ms("end", &v))
            .map_err(dt_err));
        tri!(validate_time_range(s, e).map_err(dt_err));
        let mut a = json!({ "startTime": s, "endTime": e });
        if !users.is_empty() {
            a["userIds"] = json!(users);
        }
        if !rooms.is_empty() {
            a["roomIds"] = json!(rooms);
        }
        let mut r = self.read(P, "query_busy_status", a).await;
        if let Some(results) = r
            .data
            .as_mut()
            .and_then(|d| d.get_mut("result"))
            .and_then(Value::as_array_mut)
        {
            for entry in results {
                if let Some(items) = entry.get_mut("scheduleItems").and_then(Value::as_array_mut) {
                    items.retain(|it| match it.as_object().and_then(|m| m.get("status")) {
                        None | Some(Value::Null) => false,
                        Some(Value::String(s)) => !s.is_empty(),
                        Some(_) => true,
                    });
                }
            }
        }
        r
    }

    /// 添加日程附件（dws `calendar attachment add`）。`files` 每项为 `<fileId>:<name>`（先用钉盘上传拿 fileId）。
    pub async fn calendar_attachment_add(
        &self,
        event: &str,
        files: &[String],
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let parts = clean(files);
        let args = (|| -> DtResult<Value> {
            let id = required(event, "event")?;
            if parts.is_empty() {
                return Err(DtError::validation("flag --files is required"));
            }
            let mut atts = Vec::new();
            for p in &parts {
                let idx = p.find(':').unwrap_or(0);
                if idx == 0 || idx >= p.len() - 1 {
                    return Err(DtError::validation(format!(
                        "invalid --files entry: {p}\n  hint: 每个附件必须以 <fileId>:<name> 形式提供，多个用逗号分隔，例如 --files fileId1:report.pdf,fileId2:slides.pptx"
                    )));
                }
                atts.push(json!({ "id": p[..idx].trim(), "name": p[idx + 1..].trim() }));
            }
            let mut a = json!({ "eventId": id, "attachments": atts });
            if let Some(c) = calendar_id.filter(|c| !c.is_empty()) {
                a["calendarId"] = json!(c);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("calendar attachment add")
                .to(json!({ "eventId": event, "files": parts })),
            P,
            "add_attachments",
            args,
        )
        .await
    }

    /// 查询主日历共享给了谁（dws `calendar acl list`）。
    pub async fn calendar_acl_list(&self) -> ApiResult {
        self.read(P, "list_acls", json!({})).await
    }

    /// 把我的日历共享给某人（dws `calendar acl add`）：
    /// privilege 为 `free_busy_reader|title_reader|reader|writer`；`no_notification` 不发提醒。
    pub async fn calendar_acl_add(
        &self,
        user: &str,
        privilege: &str,
        no_notification: bool,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let user = required(user, "user")?;
            let privilege = required(privilege, "privilege")?;
            if !["free_busy_reader", "title_reader", "reader", "writer"]
                .contains(&privilege.as_str())
            {
                return Err(DtError::validation(format!(
                    "invalid --privilege value: {privilege}\n  hint: 可选值: free_busy_reader(查看忙闲), title_reader(查看标题), reader(查看详情), writer(创建和编辑)"
                )));
            }
            let mut a = json!({ "userId": user, "privilege": privilege });
            if no_notification {
                a["sendNotification"] = json!(false);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("calendar acl add")
                .to(json!({ "userId": user, "privilege": privilege })),
            P,
            "add_acl",
            args,
        )
        .await
    }

    /// 删除日历访问权限（dws `calendar acl delete`）。aclId 来自 `calendar_acl_list`。
    pub async fn calendar_acl_delete(&self, acl_id: &str) -> ApiResult {
        let args = required(acl_id, "acl-id").map(|id| json!({ "aclId": id }));
        self.write(
            WriteMeta::new("calendar acl delete").to(json!({ "aclId": acl_id })),
            P,
            "delete_acl",
            args,
        )
        .await
    }

    /// 查询用户的日历本列表（dws `calendar book list`）：返回原始响应。主日历 id 固定为 `primary`。
    pub async fn calendar_book_list(&self) -> ApiResult {
        self.read(P, "list_calendars", json!({})).await
    }

    /// 查询指定日历本（dws `calendar book get`）。
    pub async fn calendar_book_get(&self, id: &str) -> ApiResult {
        let id = tri!(required(id, "id").map_err(dt_err));
        self.read(P, "get_calendar", json!({ "calendarId": id }))
            .await
    }

    /// 按名称搜索日历本（dws `calendar book search`）：返回原始响应。
    pub async fn calendar_book_search(&self, query: &str) -> ApiResult {
        let q = tri!(required(query, "query").map_err(dt_err));
        self.read(P, "search_calendar", json!({ "query": q })).await
    }

    /// 更新日历本（dws `calendar book update`）：需 owner 权限；主日历和他人共享的日历不支持。
    pub async fn calendar_book_update(
        &self,
        id: &str,
        summary: Option<&str>,
        desc: Option<&str>,
    ) -> ApiResult {
        let args = required(id, "id").map(|id| {
            let mut a = json!({ "calendarId": id });
            if let Some(s) = summary.filter(|s| !s.is_empty()) {
                a["summary"] = json!(s);
            }
            if let Some(d) = desc.filter(|d| !d.is_empty()) {
                a["description"] = json!(d);
            }
            a
        });
        self.write(
            WriteMeta::new("calendar book update").to(json!({ "calendarId": id })),
            P,
            "update_calendar",
            args,
        )
        .await
    }
}

/* ------------------------------------------------------------------ */
/* 快捷命令（internal/shortcut/calendar）                               */
/* ------------------------------------------------------------------ */

fn event_target(event: &str, calendar_id: &Option<String>) -> Value {
    let mut a = json!({ "eventId": event });
    if let Some(c) = non_empty(calendar_id) {
        a["calendarId"] = json!(c);
    }
    a
}

const EVENT_ROW: &[(&str, &[&str])] = &[
    ("eventId", &["eventId", "event_id", "id"]),
    ("summary", &["summary", "title", "name"]),
    (
        "start",
        &[
            "start",
            "startTime",
            "start_time",
            "startDateTime",
            "start_date_time",
        ],
    ),
    (
        "end",
        &["end", "endTime", "end_time", "endDateTime", "end_date_time"],
    ),
    (
        "status",
        &[
            "status",
            "eventStatus",
            "event_status",
            "responseStatus",
            "response_status",
        ],
    ),
    ("location", &["location", "locationName", "location_name"]),
];

const BOOK_ROW: &[(&str, &[&str])] = &[
    ("calendarId", &["calendarId", "calendar_id", "id"]),
    ("summary", &["summary", "name", "title"]),
    ("privilege", &["privilege", "role", "accessRole"]),
    ("type", &["type", "calendarType", "calendar_type"]),
];

impl DingTalkBot {
    /// 查询日程列表（dws `calendar +agenda`）：严格校验、投影为 eventId/summary/start/end/status/location，
    /// 并给出分页终态（complete / hasMore / nextCursor）。不传时间默认今天。
    pub async fn calendar_agenda(&self, o: CalendarAgendaOptions) -> ApiResult {
        if let Some(l) = o.limit {
            if !(1..=100).contains(&l) {
                return ApiResult::invalid("--limit 必须在 1-100 之间");
            }
        }
        let (ds, de) = today_bounds();
        let s = match &o.start {
            Some(v) => tri!(parse_rfc3339_ms("start", v)),
            None => ds,
        };
        let e = match &o.end {
            Some(v) => tri!(parse_rfc3339_ms("end", v)),
            None => de,
        };
        let mut a = json!({ "startTime": s, "endTime": e });
        if let Some(c) = &o.calendar_id {
            a["calendarId"] = json!(c);
        }
        if let Some(c) = &o.cursor {
            a["cursor"] = json!(c);
        }
        if let Some(l) = o.limit {
            a["limit"] = json!(l);
        }
        if e <= s {
            return ApiResult::invalid("--end 必须晚于 --start");
        }
        let data = tri!(fetch(self, "list_calendar_events", a).await);
        let (items, c) = tri!(require_collection(&data, OP_EVENTS, &["events"]));
        let rows = tri!(project_rows(&items, OP_EVENTS, EVENT_ROW, &["eventId"]));
        let page = tri!(pagination(&c, OP_EVENTS));
        if !page.known {
            return fail(
                OP_EVENTS,
                "missing_pagination",
                "日程列表响应缺少 hasMore/nextCursor 分页证据，不能判断结果是否完整",
            );
        }
        let mut out = json!({ "count": rows.len(), "events": rows });
        add_pagination(&mut out, &page);
        done("list_calendar_events", out)
    }

    /// 严格获取日程详情（dws `calendar +get`）：拒绝空响应 / 缺对象 / id 不符，补 `eventId`。
    pub async fn calendar_get(&self, event: &str, calendar_id: Option<&str>) -> ApiResult {
        let id = tri!(required(event, "event").map_err(dt_err));
        let cid = calendar_id.map(str::to_string);
        let data = tri!(fetch(self, "get_calendar_detail", event_target(&id, &cid)).await);
        let ev = tri!(require_event(&data, OP_DETAIL, &id));
        done(
            "get_calendar_detail",
            json!({ "event": normalize_event(&ev) }),
        )
    }

    /// 创建日程并读回验证（dws `calendar +create`）：创建响应必须有 success=true 和 eventId，
    /// 且 `get_calendar_detail` 读回的标题 / 起止时间（及传了的描述、时区、地点、忙闲）与请求一致。
    pub async fn calendar_create(&self, o: CalendarCreateOptions) -> ApiResult {
        if o.title.trim().is_empty() {
            return ApiResult::invalid("flag --title is required");
        }
        if o.title.chars().count() > 2048 {
            return ApiResult::invalid("--title 不能超过 2048 个字符");
        }
        if o.desc.as_deref().unwrap_or("").chars().count() > 5000 {
            return ApiResult::invalid("--desc 不能超过 5000 个字符");
        }
        tri!(validate_rfc_range("start", &o.start, "end", &o.end));
        tri!(check_free_busy(&o.free_busy));
        let attendees = dedupe(&o.attendees);
        if attendees.len() > 500 {
            return ApiResult::invalid("--attendees 最多 500 个 userId");
        }
        let mut params = Map::new();
        let mut verify = Map::new();
        for (k, v) in [
            ("summary", &o.title),
            ("startDateTime", &o.start),
            ("endDateTime", &o.end),
        ] {
            params.insert(k.into(), json!(v));
            verify.insert(k.into(), json!(v));
        }
        for (v, k) in [
            (&o.desc, "description"),
            (&o.timezone, "timeZone"),
            (&o.location, "location"),
            (&o.free_busy, "freeBusy"),
            (&o.calendar_id, "calendarId"),
        ] {
            if let Some(v) = v {
                params.insert(k.into(), json!(v));
                if k != "calendarId" {
                    verify.insert(k.into(), json!(v));
                }
            }
        }
        if !attendees.is_empty() {
            params.insert("attendees".into(), json!(attendees));
        }
        let rooms = dedupe(&o.rooms);
        if !rooms.is_empty() {
            params.insert("roomIds".into(), json!(rooms));
        }
        let mut w = self
            .write(
                WriteMeta::new("calendar +create")
                    .to(json!({ "title": o.title, "start": o.start, "end": o.end })),
                P,
                "create_calendar_event",
                Ok(Value::Object(params.clone())),
            )
            .await;
        if w.dry_run {
            w.data = Some(
                json!({ "dryRun": true, "executed": false, "operation": "calendar/create_calendar_event", "arguments": params }),
            );
            return w;
        }
        if !w.ok {
            return w;
        }
        let written = w.data.clone().unwrap_or(Value::Null);
        tri!(require_write_response(
            &written,
            "calendar/create_calendar_event"
        ));
        let id = nested_str(&written, &["eventId", "event_id", "id"]);
        if id.is_empty() {
            return fail(
                "calendar/create_calendar_event",
                "missing_created_id",
                "创建响应没有 eventId/id；远端效果未知",
            );
        }
        let cid = non_empty(&o.calendar_id);
        let completed = vec!["create_event".to_string()];
        let vf =
            |cause: ApiResult| verify_error(&id, &completed, "verify_event", cid, None, &cause);
        let readback = match fetch(
            self,
            "get_calendar_detail",
            event_target(&id, &o.calendar_id),
        )
        .await
        {
            Ok(d) => d,
            Err(e) => return vf(*e),
        };
        let ev = match require_event(&readback, OP_DETAIL, &id) {
            Ok(ev) => ev,
            Err(e) => return vf(*e),
        };
        if let Err(e) = verify_event(&ev, &id, &verify) {
            return vf(*e);
        }
        ApiResult {
            data: Some(
                json!({ "success": true, "eventId": id, "verified": true, "event": normalize_event(&ev) }),
            ),
            ..w
        }
    }

    /// 分阶段更新日程并读回验证（dws `calendar +update`）：先读详情确认日程存在，再依次
    /// `update_calendar_event` → `remove_calendar_participant` → `add_calendar_participant`，最后读回字段与参会人。
    /// 多阶段不是事务，失败时错误里列出已完成的步骤（data.completedSteps）。
    pub async fn calendar_update(&self, o: CalendarUpdateOptions) -> ApiResult {
        let id = tri!(required(&o.event, "event").map_err(dt_err));
        if o.start.is_some() != o.end.is_some() {
            return ApiResult::invalid("--start 与 --end 必须同时传入");
        }
        if let (Some(s), Some(e)) = (&o.start, &o.end) {
            tri!(validate_rfc_range("start", s, "end", e));
        }
        tri!(check_free_busy(&o.free_busy));
        let mut fields = Map::new();
        for (v, k) in [
            (&o.title, "summary"),
            (&o.desc, "description"),
            (&o.start, "startDateTime"),
            (&o.end, "endDateTime"),
            (&o.timezone, "timeZone"),
            (&o.location, "location"),
            (&o.free_busy, "freeBusy"),
        ] {
            if let Some(v) = v {
                fields.insert(k.into(), json!(v));
            }
        }
        let add = dedupe(&o.add_attendees);
        let remove = dedupe(&o.remove_attendees);
        if fields.len() + add.len() + remove.len() == 0 {
            return ApiResult::invalid("至少提供一个要更新的字段或参会人变更");
        }
        if add.iter().any(|a| remove.contains(a)) {
            return ApiResult::invalid(
                "同一 userId 不能同时出现在 --add-attendees 与 --remove-attendees",
            );
        }
        let target = event_target(&id, &o.calendar_id);
        let pre = tri!(fetch(self, "get_calendar_detail", target.clone()).await);
        tri!(require_event(&pre, OP_DETAIL, &id));
        if self.options().dry_run {
            let out = json!({ "dryRun": true, "executed": false, "operation": "calendar/update", "eventId": id,
                "fields": fields, "addAttendees": add, "removeAttendees": remove });
            self.log(json!({ "dir": "out", "dryRun": true, "action": "calendar +update", "to": { "eventId": id }, "tool": "calendar/update" }));
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some("calendar/update".into()),
                arguments: Some(out.clone()),
                data: Some(out),
                ..Default::default()
            };
        }
        let mut completed: Vec<String> = Vec::new();
        // 顺序与 dws 一致：字段 → 移除参会人 → 新增参会人；没有内容的阶段跳过。
        let mut stages: Vec<(&str, &str, Value)> = Vec::new();
        if !fields.is_empty() {
            let mut p = target.clone();
            for (k, v) in &fields {
                p[k] = v.clone();
            }
            stages.push(("update_event", "update_calendar_event", p));
        }
        if !remove.is_empty() {
            let mut p = target.clone();
            p["attendeesToRemove"] = json!(remove);
            stages.push(("remove_attendees", "remove_calendar_participant", p));
        }
        if !add.is_empty() {
            let mut p = target.clone();
            p["attendeesToAdd"] = json!(add);
            stages.push(("add_attendees", "add_calendar_participant", p));
        }
        for (stage, tool, params) in stages {
            let w = self
                .write(
                    WriteMeta::new(&format!("calendar +update {stage}"))
                        .to(json!({ "eventId": id })),
                    P,
                    tool,
                    Ok(params),
                )
                .await;
            if !w.ok {
                return stage_error(stage, &completed, &w);
            }
            if let Err(e) = require_write_response(
                &w.data.clone().unwrap_or(Value::Null),
                &format!("{P}/{tool}"),
            ) {
                return stage_error(stage, &completed, &e);
            }
            completed.push(stage.to_string());
        }
        let cid = non_empty(&o.calendar_id);
        let vf = |stage: &str, cause: ApiResult| {
            let outer = stage_error(stage, &completed, &cause);
            verify_error(&id, &completed, stage, cid, reason_of(&outer), &cause)
        };
        let readback = match fetch(self, "get_calendar_detail", target.clone()).await {
            Ok(d) => d,
            Err(e) => return vf("verify_event", *e),
        };
        let ev = match require_event(&readback, OP_DETAIL, &id) {
            Ok(ev) => ev,
            Err(e) => return vf("verify_event", *e),
        };
        if let Err(e) = verify_event(&ev, &id, &fields) {
            return vf("verify_event", *e);
        }
        if !add.is_empty() || !remove.is_empty() {
            let rows = match fetch(self, "get_calendar_participants", target.clone())
                .await
                .and_then(|d| attendee_project(&d))
            {
                Ok(r) => r,
                Err(e) => return vf("verify_attendees", *e),
            };
            if let Err(e) = verify_attendees(&rows, &add, &remove) {
                return vf("verify_attendees", *e);
            }
        }
        done(
            "update_calendar_event",
            json!({ "success": true, "eventId": id, "completedSteps": completed, "verified": true, "event": normalize_event(&ev) }),
        )
    }

    /// 响应日程邀请并读取终态（dws `calendar +rsvp`）：status 为 `accept|decline|tentative|needs-action`，
    /// 映射成 `accepted|declined|tentative|needsAction`；写前确认日程存在，写后读回校验 responseStatus。
    pub async fn calendar_rsvp(
        &self,
        event: &str,
        status: &str,
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let id = tri!(required(event, "event").map_err(dt_err));
        let mapped = match status {
            "accept" => "accepted",
            "decline" => "declined",
            "tentative" => "tentative",
            "needs-action" => "needsAction",
            other => {
                return ApiResult::invalid(&format!(
                    "--status 取值无效: {other}（可选 accept | decline | tentative | needs-action）"
                ))
            }
        };
        let cid = calendar_id.map(str::to_string);
        let target = event_target(&id, &cid);
        let pre = tri!(fetch(self, "get_calendar_detail", target.clone()).await);
        tri!(require_event(&pre, OP_DETAIL, &id));
        let mut params = target.clone();
        params["responseStatus"] = json!(mapped);
        let mut w = self
            .write(
                WriteMeta::new("calendar +rsvp").to(json!({ "eventId": id, "status": mapped })),
                P,
                "respond",
                Ok(params.clone()),
            )
            .await;
        if w.dry_run {
            w.data = Some(
                json!({ "dryRun": true, "executed": false, "operation": "calendar/respond", "arguments": params }),
            );
            return w;
        }
        if !w.ok {
            return w;
        }
        let written = w.data.clone().unwrap_or(Value::Null);
        tri!(require_write_response(&written, "calendar/respond"));
        let readback = tri!(fetch(self, "get_calendar_detail", target).await);
        let ev = tri!(require_event(&readback, OP_DETAIL, &id));
        let read_status = first_str(&ev, &["responseStatus", "response_status"]);
        let mut verified = read_status == mapped;
        if !read_status.is_empty() && !verified {
            return fail(
                "calendar/respond",
                "readback_status_mismatch",
                "响应日程后读回的 responseStatus 与请求不一致",
            );
        }
        if !verified {
            let ws = nested_str(&written, &["responseStatus", "response_status", "status"]);
            if !ws.is_empty() && ws != mapped {
                return fail(
                    "calendar/respond",
                    "terminal_status_mismatch",
                    "响应接口返回的状态与请求不一致",
                );
            }
            verified = ws == mapped;
        }
        ApiResult {
            data: Some(
                json!({ "success": true, "eventId": id, "responseStatus": mapped, "verified": verified,
                "verification": { "eventReadback": true, "statusReadback": !read_status.is_empty() } }),
            ),
            ..w
        }
    }

    /// 在一个日程页内搜索（dws `calendar +search-event`）：钉钉没有日程全文搜索接口，这里在
    /// `list_calendar_events` 当前页按标题 / 描述 / 地点过滤，并保留 nextCursor/hasMore（单页零命中不代表全局没有）。
    pub async fn calendar_search_event(&self, o: CalendarSearchEventOptions) -> ApiResult {
        let limit = o.limit.unwrap_or(100);
        if !(1..=100).contains(&limit) {
            return ApiResult::invalid("--limit 必须在 1-100 之间");
        }
        let (ds, de) = today_bounds_rfc3339();
        let start = non_empty(&o.start).map(str::to_string).unwrap_or(ds);
        let end = non_empty(&o.end).map(str::to_string).unwrap_or(de);
        let (s, e) = tri!(validate_rfc_range("start", &start, "end", &end));
        let mut a = json!({ "startTime": s.timestamp_millis(), "endTime": e.timestamp_millis(), "limit": limit });
        if let Some(c) = non_empty(&o.calendar_id) {
            a["calendarId"] = json!(c);
        }
        if let Some(c) = non_empty(&o.cursor) {
            a["cursor"] = json!(c);
        }
        let data = tri!(fetch(self, "list_calendar_events", a).await);
        let (items, c) = tri!(require_collection(&data, OP_EVENTS, &["events"]));
        let q = o.query.to_lowercase();
        let matched: Vec<Value> = items
            .into_iter()
            .filter(|it| {
                let m = it.as_object().cloned().unwrap_or_default();
                let text = [
                    first_str(&m, &["summary", "title", "name"]),
                    first_str(&m, &["description", "desc"]),
                    first_str(&m, &["location", "locationName", "location_name"]),
                ]
                .join("\n")
                .to_lowercase();
                text.contains(&q)
            })
            .collect();
        let rows = tri!(project_rows(
            &matched,
            OP_EVENTS,
            &[
                ("eventId", &["eventId", "event_id", "id"]),
                ("summary", &["summary", "title", "name"]),
                ("start", &["start", "startTime", "startDateTime"]),
                ("end", &["end", "endTime", "endDateTime"]),
                ("status", &["status", "eventStatus"]),
                ("location", &["location", "locationName"]),
            ],
            &["eventId"],
        ));
        let page = tri!(pagination(&c, OP_EVENTS));
        if !page.known {
            return fail(
                OP_EVENTS,
                "missing_pagination",
                "日程搜索响应缺少 hasMore/nextCursor 分页证据，不能把当前页当作完整搜索结果",
            );
        }
        let mut out = json!({ "count": rows.len(), "events": rows, "query": o.query });
        add_pagination(&mut out, &page);
        done("list_calendar_events", out)
    }

    /// 按 userId 推荐共同空闲时间（dws `calendar +suggestion`）：显式 `recommendEventTimes: []` 才算没有建议。
    pub async fn calendar_suggestion(&self, o: CalendarSuggestionOptions) -> ApiResult {
        const OP: &str = "calendar/list_suggested_event_times";
        let users = dedupe(&o.users);
        if users.is_empty() {
            return ApiResult::invalid("--users 至少包含一个非空 userId");
        }
        let duration = o.duration.unwrap_or(30);
        if !(1..=1440).contains(&duration) {
            return ApiResult::invalid("--duration 必须在 1-1440 分钟之间");
        }
        if o.start.is_some() != o.end.is_some() {
            return ApiResult::invalid("--start 与 --end 必须同时传入");
        }
        let mut a = json!({ "attendeeUserIds": users, "durationMinutes": duration.to_string() });
        if let (Some(s), Some(e)) = (&o.start, &o.end) {
            tri!(validate_rfc_range("start", s, "end", e));
            a["start"] = json!(s);
            a["end"] = json!(e);
        }
        if let Some(tz) = &o.timezone {
            a["timeZone"] = json!(tz);
        }
        let data = tri!(fetch(self, "list_suggested_event_times", a).await);
        let (items, _) = tri!(require_collection(
            &data,
            OP,
            &["recommendEventTimes", "suggestions"]
        ));
        let rows = tri!(project_rows(
            &items,
            OP,
            &[
                ("start", &["startTime", "start", "startDateTime"]),
                ("end", &["endTime", "end", "endDateTime"]),
                ("conflicts", &["timeConflictAttendees", "conflicts"]),
            ],
            &["start"],
        ));
        for (i, r) in rows.iter().enumerate() {
            if r.get("end").is_none_or(empty_value) {
                return fail(
                    OP,
                    "malformed_collection_item",
                    format!("建议时段第 {i} 项缺少结束时间"),
                );
            }
        }
        done(
            "list_suggested_event_times",
            json!({ "count": rows.len(), "suggestions": rows, "complete": true }),
        )
    }

    /// 查看日程参会人（dws `calendar +attendee-list`）：投影为 displayName/userId/responseStatus/self。
    pub async fn calendar_attendee_list_projected(
        &self,
        event: &str,
        calendar_id: Option<&str>,
    ) -> ApiResult {
        let id = tri!(required(event, "event").map_err(dt_err));
        let mut a = json!({ "eventId": id });
        if let Some(c) = calendar_id {
            a["calendarId"] = json!(c);
        }
        let data = tri!(fetch(self, "get_calendar_participants", a).await);
        let rows = tri!(attendee_project(&data));
        done(
            "get_calendar_participants",
            json!({ "count": rows.len(), "attendees": rows }),
        )
    }

    /// 按名称模糊搜索会议室（dws `calendar +room-search`，不检查可用性）：投影为 roomId/roomName/capacity/location。
    pub async fn calendar_room_search_by_name(&self, room_name: &str) -> ApiResult {
        const OP: &str = "calendar/search_rooms";
        let name = tri!(required(room_name, "room-name").map_err(dt_err));
        let data = tri!(fetch(self, "search_rooms", json!({ "roomName": name })).await);
        let (items, _) = tri!(require_collection(
            &data,
            OP,
            &["rooms", "roomList", "meetingRooms", "items", "list"]
        ));
        let rows = tri!(project_rows(
            &items,
            OP,
            &[
                ("roomId", &["roomId", "room_id", "id"]),
                ("roomName", &["roomName", "room_name", "name", "summary"]),
                (
                    "capacity",
                    &["capacity", "seats", "seatCount", "seat_count"]
                ),
                ("location", &["location", "floor", "building", "address"]),
            ],
            &["roomId"],
        ));
        done(
            "search_rooms",
            json!({ "count": rows.len(), "rooms": rows }),
        )
    }

    /// 按时间段严格搜索可用会议室（dws `calendar +room-find`）：默认当前时间 +1 分钟起 1 小时，
    /// limit 1-100（默认 20）、page ≥0（默认 0），返回当前页与页码信息。
    pub async fn calendar_room_find(&self, o: CalendarRoomFindOptions) -> ApiResult {
        const OP: &str = "calendar/query_available_meeting_room";
        let page_size = o.limit.unwrap_or(20);
        if !(1..=100).contains(&page_size) {
            return ApiResult::invalid("--limit 必须是 1-100 之间的整数");
        }
        let page_index = o.page.unwrap_or(0);
        if page_index < 0 {
            return ApiResult::invalid("--page 必须是大于或等于 0 的整数");
        }
        let now = Utc::now();
        let start = non_empty(&o.start)
            .map(str::to_string)
            .unwrap_or_else(|| rfc3339_cst(now + Duration::minutes(1)));
        let end = non_empty(&o.end)
            .map(str::to_string)
            .unwrap_or_else(|| rfc3339_cst(now + Duration::hours(1)));
        let s = tri!(parse_rfc3339_ms("start", &start));
        let e = tri!(parse_rfc3339_ms("end", &end));
        if e <= s {
            return ApiResult::invalid("--end 必须晚于 --start");
        }
        let mut a = json!({ "startTime": s, "endTime": e, "pageSize": page_size.to_string(), "pageIndex": page_index.to_string() });
        if o.available {
            a["needAvailable"] = json!(true);
        }
        if let Some(g) = &o.group_id {
            a["groupId"] = json!(g);
        }
        if let Some(n) = &o.room_name {
            a["roomName"] = json!(n.trim());
        }
        let data = tri!(fetch(self, "query_available_meeting_room", a).await);
        let (items, c) = tri!(require_collection(
            &data,
            OP,
            &[
                "rooms",
                "roomList",
                "meetingRoomList",
                "meetingRooms",
                "items",
                "list"
            ]
        ));
        let rows = tri!(project_rows(
            &items,
            OP,
            &[
                ("roomId", &["roomId", "room_id", "id"]),
                ("roomName", &["roomName", "room_name", "name", "summary"]),
                (
                    "capacity",
                    &["capacity", "maxCapacity", "seatCount", "seats"]
                ),
                ("groupId", &["groupId", "group_id"]),
                ("supportRecurring", &["supportRecurring"]),
            ],
            &["roomId"],
        ));
        let mut out = json!({ "count": rows.len(), "rooms": rows, "page": page_index, "pageSize": page_size, "complete": false });
        for k in ["hasMore", "totalCount", "total", "pageIndex", "pageSize"] {
            if let Some(v) = c.get(k).filter(|v| !v.is_null()) {
                out[k] = v.clone();
            }
        }
        if let Some(h) = out.get("hasMore").and_then(Value::as_bool) {
            out["complete"] = json!(!h);
        }
        done("query_available_meeting_room", out)
    }

    /// 会议室分组列表（dws `calendar +room-groups`）：投影为 groupId/groupName。
    pub async fn calendar_room_groups(&self, limit: Option<u32>, page: Option<u32>) -> ApiResult {
        const OP: &str = "calendar/list_meeting_room_groups";
        let mut a = json!({});
        if let Some(l) = limit {
            a["pageSize"] = json!(l.to_string());
        }
        if let Some(p) = page {
            a["pageIndex"] = json!(p.to_string());
        }
        let data = tri!(fetch(self, "list_meeting_room_groups", a).await);
        let (items, _) = tri!(require_collection(
            &data,
            OP,
            &["groupList", "groups", "items", "list"]
        ));
        let rows = tri!(project_rows(
            &items,
            OP,
            &[
                ("groupId", &["groupId", "group_id", "id"]),
                ("groupName", &["groupName", "group_name", "name", "summary"]),
            ],
            &["groupId"],
        ));
        done(
            "list_meeting_room_groups",
            json!({ "count": rows.len(), "groups": rows }),
        )
    }

    /// 查询用户 / 会议室闲忙（dws `calendar +freebusy`）：展开为忙碌时段列表 `busy: [{start,end}]`，`free` = 无忙碌时段。
    pub async fn calendar_freebusy(&self, o: CalendarFreebusyOptions) -> ApiResult {
        const OP: &str = "calendar/query_busy_status";
        if o.users.is_empty() && o.rooms.is_empty() {
            return ApiResult::invalid("--users 与 --rooms 至少指定其一");
        }
        let s = tri!(parse_rfc3339_ms("start", &o.start));
        let e = tri!(parse_rfc3339_ms("end", &o.end));
        let mut a = json!({ "startTime": s, "endTime": e });
        if !o.users.is_empty() {
            a["userIds"] = json!(o.users);
        }
        if !o.rooms.is_empty() {
            a["roomIds"] = json!(o.rooms);
        }
        let data = tri!(fetch(self, "query_busy_status", a).await);
        let (entries, _) = tri!(require_collection(&data, OP, &["busy", "entries"]));
        let busy_time = |v: Option<&Value>| -> Value {
            let v = v.cloned().unwrap_or(Value::Null);
            if let Some(o) = v.as_object() {
                if let Some(d) = o.get("dateTime") {
                    return d.clone();
                }
                if let Some(d) = o.get("date") {
                    return d.clone();
                }
            }
            v
        };
        let mut busy = Vec::new();
        for (ei, entry) in entries.iter().enumerate() {
            let Some(raw) = entry.get("scheduleItems") else {
                return fail(
                    OP,
                    "missing_schedule_items",
                    format!("result[{ei}] 缺少 scheduleItems"),
                );
            };
            let Some(items) = raw.as_array() else {
                return fail(
                    OP,
                    "malformed_schedule_items",
                    format!("result[{ei}].scheduleItems 不是数组"),
                );
            };
            tri!(validate_items(items, OP, "scheduleItems"));
            for (ii, it) in items.iter().enumerate() {
                let st = busy_time(it.get("start"));
                let en = busy_time(it.get("end"));
                if empty_value(&st) || empty_value(&en) {
                    return fail(
                        OP,
                        "malformed_schedule_time",
                        format!("scheduleItems[{ii}] 缺少开始或结束时间"),
                    );
                }
                busy.push(json!({ "start": st, "end": en }));
            }
        }
        done(
            "query_busy_status",
            json!({ "count": busy.len(), "free": busy.is_empty(), "busy": busy, "complete": true }),
        )
    }

    /// 查询日历本列表（dws `calendar +book-list`）：投影为 calendarId/summary/privilege/type/description。
    pub async fn calendar_book_list_projected(&self) -> ApiResult {
        const OP: &str = "calendar/list_calendars";
        let data = tri!(fetch(self, "list_calendars", json!({})).await);
        let (items, _) = tri!(require_collection(
            &data,
            OP,
            &["calendars", "calendarList", "items", "list"]
        ));
        let mut aliases = BOOK_ROW.to_vec();
        aliases.push(("description", &["description", "desc"]));
        let rows = tri!(project_rows(&items, OP, &aliases, &["calendarId"]));
        done(
            "list_calendars",
            json!({ "count": rows.len(), "calendars": rows }),
        )
    }

    /// 按名称模糊搜索日历本（dws `calendar +book-search`）：投影为 calendarId/summary/privilege/type。
    pub async fn calendar_book_search_projected(&self, query: &str) -> ApiResult {
        const OP: &str = "calendar/search_calendar";
        let q = tri!(required(query, "query").map_err(dt_err));
        let data = tri!(fetch(self, "search_calendar", json!({ "query": q })).await);
        let (items, _) = tri!(require_collection(
            &data,
            OP,
            &["calendars", "calendarList", "items", "list"]
        ));
        let rows = tri!(project_rows(&items, OP, BOOK_ROW, &["calendarId"]));
        done(
            "search_calendar",
            json!({ "count": rows.len(), "calendars": rows }),
        )
    }
}
