//! dws `report` 产品（钉钉日志）：收件箱、发件箱、最新日志、模板、单条详情 / 统计、提交、定时日志。
//!
//! 移植自 dws `internal/shortcut/report/{report,latest,scheduled,common}.go`（`report +inbox-list` 等
//! 快捷命令）与 `internal/helpers/report.go`（`report template / entry / inbox / outbox / scheduled ...`
//! 原子命令及其废弃别名）。两边都有的命令合并成一个方法，按快捷命令的严格校验实现；
//! 方法注释里标了对应的 dws 命令。
//!
//! 写操作走 [`DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。

use std::collections::{HashMap, HashSet};

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{files, DtResult};
use crate::products::oa::common::{
    as_int, cst, done, fail, parse_flex_millis, post_write, required, rerr, trim_list, verr,
};

const P: &str = "report";
const MAX_INBOX_DAYS: i64 = 180;
const MAX_OUTBOX_DAYS: i64 = 20;
const DAY_MS: i64 = 24 * 3600 * 1000;
const LATEST_PAGE_SIZE: i64 = 20;
const LATEST_MAX_PAGES: usize = 10;
const LATEST_MAX_ITEMS: usize = 200;
const CONTENTS_MAX_BYTES: u64 = 10 * 1024 * 1024;
const OPEN_LINK_TEXT: &str = "在钉钉中查看日志";
const OPEN_LINK_DESC: &str = "点击后打开钉钉客户端的日志详情页，可查看或修改刚创建的日志。";

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `report_inbox_list` 选项（`report +inbox-list` / `report inbox list`）。
#[derive(Debug, Clone, Default)]
pub struct ReportInboxListOptions {
    /// 开始时间 ISO-8601（RFC3339，如 `2026-03-10T00:00:00+08:00`），必填
    pub start: String,
    /// 结束时间 ISO-8601，必填；必须晚于开始时间，跨度不超过 180 天
    pub end: String,
    /// 分页游标（默认 0，不能小于 0）
    pub cursor: Option<i64>,
    /// 每页条数 1-20（默认 20）
    pub size: Option<i64>,
    /// 按发送人 staffId 过滤
    pub sender_user_ids: Vec<String>,
}

/// `report_outbox_list` 选项（`report +outbox-list` / `report outbox list`）。
#[derive(Debug, Clone, Default)]
pub struct ReportOutboxListOptions {
    /// 分页游标（默认 0）
    pub cursor: Option<i64>,
    /// 每页条数 1-20（默认 20）
    pub size: Option<i64>,
    /// 创建开始时间 ISO-8601；不传默认“今天 23:59:59 往前 20 天”
    pub start: Option<String>,
    /// 创建结束时间 ISO-8601；不传默认今天 23:59:59（东八区）
    pub end: Option<String>,
    /// 修改开始时间 ISO-8601；必须与 `modified_end` 成对提供，跨度不超过 20 天
    pub modified_start: Option<String>,
    pub modified_end: Option<String>,
    /// 日志模板名称
    pub template_name: Option<String>,
}

/// `report_latest` 选项（`report +report-latest`）。
#[derive(Debug, Clone, Default)]
pub struct ReportLatestOptions {
    /// 按日志模板名称精确过滤
    pub keyword: Option<String>,
    /// 创建开始时间 ISO-8601；与 `end` 成对提供（默认最近 20 天）
    pub start: Option<String>,
    pub end: Option<String>,
}

/// `report_entry_submit` 选项（`report entry submit` / 废弃别名 `report create`）。
#[derive(Debug, Clone, Default)]
pub struct ReportSubmitOptions {
    /// 日志模板 ID（必填，来自 `report_template_list`）
    pub template_id: String,
    /// contents JSON 数组：每项含 key / sort / content / contentType / type
    pub contents: Option<Value>,
    /// 从文件读取 contents JSON（工作目录内相对路径，≤10 MiB；优先于 `contents`）
    pub contents_file: Option<String>,
    /// 创建来源标识（默认 `dws`）
    pub dd_from: Option<String>,
    /// 是否发送到日志接收人单聊
    pub to_chat: bool,
    /// 接收人 userId（必填；无接收人的日志提交后对任何人都不可见）
    pub to_user_ids: Vec<String>,
    /// 定时发送时间 ISO-8601（带时区）；传入后创建定时日志，原样传给服务端
    pub scheduled_send_time: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 校验 / 投影                                                         */
/* ------------------------------------------------------------------ */

/// dws `reportParseISOMillis`：只接受 RFC3339。
fn parse_rfc3339(flag: &str, v: &str) -> DtResult<i64> {
    chrono::DateTime::parse_from_rfc3339(v.trim())
        .map(|t| t.timestamp_millis())
        .map_err(|_| {
            verr(format!(
                "--{flag} 时间格式无效，需 ISO-8601（如 2026-03-10T00:00:00+08:00）"
            ))
        })
}

fn validate_page(cursor: i64, size: i64) -> DtResult<()> {
    if cursor < 0 {
        return Err(verr("--cursor 不能小于 0"));
    }
    if !(1..=20).contains(&size) {
        return Err(verr("--size 必须在 1 到 20 之间"));
    }
    Ok(())
}

fn validate_range(sn: &str, sv: &str, en: &str, ev: &str, max_days: i64) -> DtResult<(i64, i64)> {
    let s = parse_rfc3339(sn, sv)?;
    let e = parse_rfc3339(en, ev)?;
    if e <= s {
        return Err(verr("结束时间必须晚于开始时间"));
    }
    if max_days > 0 && e - s > max_days * DAY_MS {
        return Err(verr(format!("时间范围不能超过 {max_days} 天")));
    }
    Ok((s, e))
}

/// 续页游标必须严格前进（dws `reportValidateContinuation`）。
fn check_continuation(page: &Page, current: i64) -> DtResult<()> {
    if page.has_more && page.next.is_none_or(|n| n <= current) {
        return Err(rerr(
            "stalled_cursor",
            "Report continuation cursor 没有严格前进",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default)]
struct Page {
    has_more: bool,
    next: Option<i64>,
}

fn obj(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

/// dws `reportRequireSuccess`（只接受布尔 success）。
fn require_success(data: &Value) -> DtResult<&Map<String, Value>> {
    let m = obj(data).filter(|m| !m.is_empty()).ok_or_else(|| {
        rerr(
            "empty_tool_response",
            "服务返回空响应，无法证明 Report 调用成功或结果确实为空",
        )
    })?;
    match m.get("success") {
        None => Err(rerr("missing_success", "Report 响应缺少 success 业务状态")),
        Some(Value::Bool(true)) => Ok(m),
        Some(Value::Bool(false)) => Err(rerr(
            "remote_failure",
            error_msg(m, "Report 服务明确返回失败"),
        )),
        Some(_) => Err(rerr("invalid_success_type", "Report success 应为布尔值")),
    }
}

/// dws `scheduledRequireSuccess`：布尔 true 或字符串 "true"。
fn require_success_scheduled(data: &Value) -> DtResult<&Map<String, Value>> {
    let m = obj(data).filter(|m| !m.is_empty()).ok_or_else(|| {
        rerr(
            "empty_tool_response",
            "服务返回空响应，无法证明定时日志调用成功或结果确实为空",
        )
    })?;
    match m.get("success") {
        None => Err(rerr("missing_success", "定时日志响应缺少 success 业务状态")),
        Some(Value::Bool(true)) => Ok(m),
        Some(Value::String(s)) if s.trim().eq_ignore_ascii_case("true") => Ok(m),
        Some(Value::Bool(false)) | Some(Value::String(_)) => Err(rerr(
            "remote_failure",
            error_msg(m, "定时日志服务明确返回失败"),
        )),
        Some(_) => Err(rerr(
            "invalid_success_type",
            "定时日志 success 应为布尔值或 \"true\" 字符串",
        )),
    }
}

fn error_msg(m: &Map<String, Value>, fallback: &str) -> String {
    ["errorMsg", "errorMessage", "message"]
        .iter()
        .find_map(|k| {
            m.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback)
        .to_string()
}

fn object_items<'a>(v: &'a Value, path: &str) -> DtResult<Vec<&'a Map<String, Value>>> {
    let arr = v
        .as_array()
        .ok_or_else(|| rerr("malformed_collection", format!("Report {path} 应为数组")))?;
    arr.iter()
        .enumerate()
        .map(|(i, x)| {
            x.as_object()
                .filter(|m| !m.is_empty())
                .ok_or_else(|| rerr("malformed_item", format!("Report {path}[{i}] 不是非空对象")))
        })
        .collect()
}

/// dws `reportRequiredString`：多个别名都出现时必须一致。
fn required_str(item: &Map<String, Value>, i: usize, keys: &[&str]) -> DtResult<String> {
    let mut sel = String::new();
    for k in keys {
        match item.get(*k) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) if !s.trim().is_empty() => {
                let s = s.trim();
                if !sel.is_empty() && sel != s {
                    return Err(rerr(
                        "conflicting_item_identity",
                        format!("Report 结果第 {i} 项的身份字段冲突"),
                    ));
                }
                sel = s.to_string();
            }
            Some(_) => {
                return Err(rerr(
                    "malformed_item",
                    format!("Report 结果第 {i} 项的 {k} 必须是非空字符串"),
                ))
            }
        }
    }
    if sel.is_empty() {
        return Err(rerr(
            "missing_item_identity",
            format!("Report 结果第 {i} 项缺少稳定身份"),
        ));
    }
    Ok(sel)
}

fn optional_str(item: &Map<String, Value>, i: usize, keys: &[&str]) -> DtResult<String> {
    for k in keys {
        match item.get(*k) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) => return Ok(s.trim().to_string()),
            Some(_) => {
                return Err(rerr(
                    "malformed_item",
                    format!("Report 结果第 {i} 项的 {k} 应为字符串"),
                ))
            }
        }
    }
    Ok(String::new())
}

fn optional_int(item: &Map<String, Value>, i: usize, keys: &[&str]) -> DtResult<Option<i64>> {
    for k in keys {
        match item.get(*k) {
            None | Some(Value::Null) => continue,
            Some(v) => {
                return as_int(v).map(Some).ok_or_else(|| {
                    rerr(
                        "malformed_item",
                        format!("Report 结果第 {i} 项的 {k} 应为整数"),
                    )
                })
            }
        }
    }
    Ok(None)
}

/// dws `reportListCollection`：`result` 为数组，或带 `report_list` 的对象。返回 (items, 分页容器)。
#[allow(clippy::type_complexity)]
fn list_collection(
    data: &Value,
) -> DtResult<(
    Vec<&Map<String, Value>>,
    &Map<String, Value>,
    &Map<String, Value>,
)> {
    let top = require_success(data)?;
    let result = top
        .get("result")
        .ok_or_else(|| rerr("missing_collection", "Report 成功响应缺少 result 日志集合"))?;
    if result.is_array() {
        return Ok((object_items(result, "result")?, top, top));
    }
    let c = result.as_object().ok_or_else(|| {
        rerr(
            "malformed_collection",
            "Report result 应为数组或带 report_list 的对象",
        )
    })?;
    let raw = c.get("report_list").ok_or_else(|| {
        rerr(
            "missing_collection",
            "Report 成功响应缺少 result.report_list 数组",
        )
    })?;
    Ok((object_items(raw, "result.report_list")?, top, c))
}

/// 分页证据（dws `reportPage` / `scheduledPage`）；`string_cursor` 为定时日志的字符串游标兼容。
fn page_evidence(
    top: &Map<String, Value>,
    c: &Map<String, Value>,
    count: usize,
    string_cursor: bool,
) -> DtResult<Page> {
    let mut raw = top.get("hasMore");
    if let Some(n) = c.get("hasMore") {
        if raw.is_some_and(|r| r != n) {
            return Err(rerr(
                "conflicting_pagination",
                "Report 顶层与 result.hasMore 冲突",
            ));
        }
        raw = Some(n);
    }
    let has_more = match raw {
        None => {
            return Err(rerr(
                "missing_pagination",
                "Report 列表缺少 hasMore，不能把当前页宣称为完整结果",
            ))
        }
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(rerr("malformed_pagination", "Report hasMore 应为布尔值")),
    };
    let mut next: Option<i64> = None;
    for o in [top, c] {
        for k in ["nextCursor", "cursor"] {
            let Some(v) = o.get(k).filter(|v| !v.is_null()) else {
                continue;
            };
            let n = as_int(v).or_else(|| {
                if string_cursor {
                    v.as_str().and_then(|s| s.trim().parse().ok())
                } else {
                    None
                }
            });
            let Some(n) = n else {
                return Err(rerr("malformed_pagination", format!("Report {k} 应为整数")));
            };
            if next.is_some_and(|x| x != n) {
                return Err(rerr(
                    "conflicting_pagination",
                    "Report continuation cursor 字段冲突",
                ));
            }
            next = Some(n);
        }
    }
    if !has_more {
        // 终止页回显的 cursor 只是页收据，不是续页凭据
        return Ok(Page::default());
    }
    if count == 0 {
        return Err(rerr(
            "empty_page_with_continuation",
            "Report 空页仍声明 hasMore=true",
        ));
    }
    match next {
        Some(n) if n > 0 => Ok(Page {
            has_more: true,
            next: Some(n),
        }),
        _ => Err(rerr(
            "missing_next_cursor",
            "hasMore=true 时必须返回正整数 continuation cursor",
        )),
    }
}

/// dws `reportProjectEntries`。
fn project_entries(data: &Value) -> DtResult<(Vec<Value>, Page)> {
    let (items, top, container) = list_collection(data)?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = required_str(item, i, &["reportId", "report_id", "report_Id"])?;
        if !seen.insert(id.clone()) {
            return Err(rerr(
                "duplicate_item_identity",
                "当前 Report 页包含重复 reportId",
            ));
        }
        let mut p = Map::new();
        p.insert("reportId".into(), json!(id));
        for (dst, keys) in [
            (
                "templateName",
                &[
                    "templateName",
                    "template_name",
                    "reportTemplateName",
                    "report_template_name",
                ][..],
            ),
            (
                "creatorName",
                &[
                    "creatorName",
                    "creator_name",
                    "creatorUserName",
                    "senderName",
                    "authorName",
                ][..],
            ),
            (
                "creatorUserId",
                &[
                    "creatorUserId",
                    "creator_user_id",
                    "creatorId",
                    "senderUserId",
                    "userId",
                ][..],
            ),
        ] {
            let v = optional_str(item, i, keys)?;
            if !v.is_empty() {
                p.insert(dst.into(), json!(v));
            }
        }
        for (dst, keys) in [
            (
                "createTime",
                &["createTime", "create_time", "gmtCreate", "sendTime"][..],
            ),
            (
                "modifiedTime",
                &["modifiedTime", "modified_time", "gmtModified", "modifyTime"][..],
            ),
        ] {
            if let Some(v) = optional_int(item, i, keys)? {
                p.insert(dst.into(), json!(v));
            }
        }
        out.push(Value::Object(p));
    }
    let page = page_evidence(top, container, out.len(), false)?;
    Ok((out, page))
}

/// dws `reportProjectTemplates`：顶层 `items[{report_template_id, report_template_name, last_modified_time}]`。
fn project_templates(data: &Value) -> DtResult<Vec<Value>> {
    let top = require_success(data)?;
    let raw = top
        .get("items")
        .ok_or_else(|| rerr("missing_collection", "Report 模板响应缺少 items 数组"))?;
    let items = object_items(raw, "items")?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = required_str(item, i, &["report_template_id"])?;
        let name = required_str(item, i, &["report_template_name"])?;
        if !seen.insert(id.clone()) {
            return Err(rerr(
                "duplicate_item_identity",
                "Report 模板响应包含重复 templateId",
            ));
        }
        let mut p = Map::new();
        p.insert("templateId".into(), json!(id));
        p.insert("name".into(), json!(name));
        if let Some(t) = optional_int(item, i, &["last_modified_time"])? {
            p.insert("lastModifiedTime".into(), json!(t));
        }
        out.push(Value::Object(p));
    }
    Ok(out)
}

/// dws `reportProjectDetail`。
fn project_detail(data: &Value, expected: &str) -> DtResult<Value> {
    let top = require_success(data)?;
    let r = top
        .get("result")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| rerr("missing_result", "Report 详情成功响应缺少非空 result 对象"))?;
    let id = required_str(r, 0, &["report_Id", "reportId", "report_id"])?;
    if id != expected {
        return Err(rerr(
            "identity_mismatch",
            "Report 详情 reportId 与请求目标不一致",
        ));
    }
    let mut p = Map::new();
    p.insert("reportId".into(), json!(id));
    for (dst, keys) in [
        ("title", &["report_name", "reportName", "title"][..]),
        (
            "templateName",
            &["report_template_name", "templateName"][..],
        ),
        ("creatorName", &["creatorName", "senderName"][..]),
    ] {
        let v = optional_str(r, 0, keys)?;
        if !v.is_empty() {
            p.insert(dst.into(), json!(v));
        }
    }
    for (dst, keys) in [
        ("createTime", &["createTime", "create_time"][..]),
        ("modifiedTime", &["modifiedTime", "modified_time"][..]),
    ] {
        if let Some(v) = optional_int(r, 0, keys)? {
            p.insert(dst.into(), json!(v));
        }
    }
    let raw = r.get("report_content").ok_or_else(|| {
        rerr(
            "missing_collection",
            "Report 详情缺少 result.report_content 数组",
        )
    })?;
    let mut fields = Vec::new();
    for (i, f) in object_items(raw, "result.report_content")?
        .iter()
        .enumerate()
    {
        let key = required_str(f, i, &["key"])?;
        let Some(Value::String(value)) = f.get("value") else {
            return Err(rerr(
                "malformed_item",
                format!("Report 详情字段第 {i} 项的 value 必须是字符串"),
            ));
        };
        let (Some(sort), Some(ty)) = (
            f.get("sort").and_then(as_int),
            f.get("type").and_then(as_int),
        ) else {
            return Err(rerr(
                "malformed_item",
                format!("Report 详情字段第 {i} 项的 sort/type 必须是整数"),
            ));
        };
        fields.push(json!({ "key": key, "value": value, "sort": sort, "type": ty }));
    }
    p.insert("fields".into(), Value::Array(fields));
    Ok(Value::Object(p))
}

/// dws `projectScheduledList`。
fn project_scheduled(data: &Value) -> DtResult<(Vec<Value>, Page)> {
    let top = require_success_scheduled(data)?;
    let result = top.get("result").ok_or_else(|| {
        rerr(
            "missing_collection",
            "定时日志成功响应缺少 result.report_list 数组",
        )
    })?;
    let c = result.as_object().ok_or_else(|| {
        rerr(
            "malformed_collection",
            "定时日志 result 应为带 report_list 的对象",
        )
    })?;
    let raw = c.get("report_list").ok_or_else(|| {
        rerr(
            "missing_collection",
            "定时日志成功响应缺少 result.report_list 数组",
        )
    })?;
    let items = object_items(raw, "result.report_list")?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = required_str(item, i, &["report_id", "reportId", "report_Id"])?;
        if !seen.insert(id.clone()) {
            return Err(rerr(
                "duplicate_item_identity",
                "当前定时日志页包含重复 reportId",
            ));
        }
        let send = match item.get("scheduledSendTime") {
            None | Some(Value::Null) => {
                return Err(rerr(
                    "missing_scheduled_send_time",
                    format!("定时日志第 {i} 项缺少 scheduledSendTime 计划发送时间"),
                ))
            }
            Some(Value::String(s)) => match s.trim().parse::<i64>() {
                Ok(ms) if ms > 0 => ms,
                _ => return Err(rerr(
                    "malformed_scheduled_send_time",
                    format!(
                        "定时日志第 {i} 项的 scheduledSendTime 应为正整数毫秒时间戳，实际为 {s:?}"
                    ),
                )),
            },
            Some(_) => {
                return Err(rerr(
                    "malformed_scheduled_send_time",
                    format!("定时日志第 {i} 项的 scheduledSendTime 应为毫秒时间戳字符串"),
                ))
            }
        };
        let mut p = Map::new();
        p.insert("reportId".into(), json!(id));
        p.insert("scheduledSendTime".into(), json!(send));
        for (dst, keys) in [
            ("title", &["report_name", "reportName"][..]),
            (
                "templateId",
                &["report_template_id", "reportTemplateId"][..],
            ),
            (
                "templateName",
                &["report_template_name", "reportTemplateName"][..],
            ),
        ] {
            let v = optional_str(item, i, keys)?;
            if !v.is_empty() {
                p.insert(dst.into(), json!(v));
            }
        }
        out.push(Value::Object(p));
    }
    let page = page_evidence(top, c, out.len(), true)?;
    Ok((out, page))
}

/// dws `projectScheduledCancel`。
fn project_cancel(data: &Value, requested: &str) -> DtResult<Value> {
    let m = require_success_scheduled(data)?;
    let result = match m.get("cancelResult").and_then(Value::as_str) {
        Some(s @ ("CANCELLED" | "ALREADY_SENT")) => s,
        _ => {
            return Err(rerr(
                "malformed_cancel_result",
                format!(
                    "cancelResult 应为 CANCELLED 或 ALREADY_SENT，实际为 {}",
                    m.get("cancelResult").unwrap_or(&Value::Null)
                ),
            ))
        }
    };
    let echoed = m
        .get("reportId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| rerr("missing_cancel_identity", "取消响应缺少 reportId 回显"))?;
    if echoed != requested {
        return Err(rerr(
            "identity_mismatch",
            "取消响应 reportId 与请求目标不一致",
        ));
    }
    Ok(json!({ "success": true, "reportId": echoed, "cancelResult": result }))
}

fn page_payload(rows: Vec<Value>, page: Page) -> Value {
    let mut p = Map::new();
    p.insert("count".into(), json!(rows.len()));
    p.insert("reports".into(), Value::Array(rows));
    p.insert("complete".into(), json!(!page.has_more));
    if let (true, Some(n)) = (page.has_more, page.next) {
        p.insert("nextCursor".into(), json!(n.to_string()));
    }
    Value::Object(p)
}

/* ---------------- 提交 contents ---------------- */

fn contents_err(msg: impl Into<String>) -> crate::dingtalk::DtError {
    verr(format!(
        "{}（contents 每项必须含 key/sort/content/contentType/type；key/sort/type 来自 report template get，type=1 时 contentType=markdown，其余类型用 origin）",
        msg.into()
    ))
}

/// 整数或整数字符串 → 字符串（dws `reportScalarToString`）。
fn scalar_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(_) => as_int(v).map(|i| i.to_string()),
        _ => None,
    }
}

/// dws `validateAndNormalizeReportContents`。
fn normalize_contents(contents: &mut [Value]) -> DtResult<()> {
    if contents.is_empty() {
        return Err(contents_err("contents 至少要有一项"));
    }
    for (i, item) in contents.iter_mut().enumerate() {
        let Some(m) = item.as_object_mut() else {
            return Err(contents_err(format!("contents[{i}] 必须是对象")));
        };
        let req = |m: &Map<String, Value>, f: &str| -> DtResult<String> {
            match m.get(f) {
                None => Err(contents_err(format!("contents[{i}].{f} 必填"))),
                Some(Value::String(s)) => {
                    if f == "content" {
                        return Ok(s.clone());
                    }
                    let t = s.trim();
                    if t.is_empty() {
                        Err(contents_err(format!("contents[{i}].{f} 不能为空")))
                    } else {
                        Ok(t.to_string())
                    }
                }
                Some(_) => Err(contents_err(format!("contents[{i}].{f} 必须是字符串"))),
            }
        };
        let key = req(m, "key")?;
        let sort = {
            let v = m
                .get("sort")
                .ok_or_else(|| contents_err(format!("contents[{i}].sort 必填")))?;
            let raw = scalar_to_string(v).ok_or_else(|| {
                contents_err(format!("contents[{i}].sort 必须是整数或整数字符串"))
            })?;
            let s = raw.trim().to_string();
            if s.is_empty() {
                return Err(contents_err(format!("contents[{i}].sort 不能为空")));
            }
            if s.parse::<i64>().is_err() {
                return Err(contents_err(format!(
                    "contents[{i}].sort={raw:?} 无效；请使用 template get 的 field_sort"
                )));
            }
            s
        };
        let content = req(m, "content")?;
        let ty = {
            let v = m
                .get("type")
                .ok_or_else(|| contents_err(format!("contents[{i}].type 必填")))?;
            let raw = scalar_to_string(v).ok_or_else(|| {
                contents_err(format!(
                    "contents[{i}].type 必须是正整数或 template get 返回的 field_type 别名"
                ))
            })?;
            let t = raw.trim().to_lowercase();
            let alias = match t.as_str() {
                "1" | "text" | "markdown" | "文本" => Some("1"),
                "2" | "number" | "num" | "数字" => Some("2"),
                "3" | "single" | "single_select" | "radio" | "单选" => Some("3"),
                "5" | "date" | "日期" => Some("5"),
                "7" | "multi" | "multi_select" | "checkbox" | "多选" => Some("7"),
                "8" | "image" | "picture" | "图片" => Some("8"),
                "9" | "attachment" | "file" | "附件" => Some("9"),
                _ => None,
            };
            match alias {
                Some(a) => a.to_string(),
                None if t.parse::<i64>().is_ok_and(|n| n > 0) => t,
                None => {
                    return Err(contents_err(format!(
                        "contents[{i}].type={raw:?} 无效；请使用 template get 返回的 field_type（正整数，如 1/13/16）"
                    )))
                }
            }
        };
        let ct = {
            let v = m
                .get("contentType")
                .ok_or_else(|| contents_err(format!("contents[{i}].contentType 必填")))?;
            let raw = scalar_to_string(v)
                .ok_or_else(|| contents_err(format!("contents[{i}].contentType 必须是字符串")))?;
            let c = raw.trim().to_lowercase();
            if ty == "1" {
                if c == "markdown" || c == "text" {
                    "markdown"
                } else {
                    return Err(contents_err(format!(
                        "contents[{i}].contentType={raw:?} 对 type=1 无效；请使用 \"markdown\""
                    )));
                }
            } else if c == "origin" || c == "raw" {
                "origin"
            } else {
                return Err(contents_err(format!(
                    "contents[{i}].contentType={raw:?} 对 type={ty} 无效；请使用 \"origin\""
                )));
            }
        };
        m.insert("key".into(), json!(key));
        m.insert("sort".into(), json!(sort));
        m.insert("content".into(), json!(content));
        m.insert("type".into(), json!(ty));
        m.insert("contentType".into(), json!(ct));
    }
    Ok(())
}

/* ---------------- 提交后补链接 ---------------- */

fn report_id_of(body: &Map<String, Value>) -> String {
    let from = |m: &Map<String, Value>| {
        [
            "reportId",
            "reportID",
            "report_id",
            "report_Id",
            "report-id",
        ]
        .iter()
        .find_map(|k| {
            m.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
    };
    if let Some(id) = from(body) {
        return id;
    }
    match body.get("result") {
        Some(Value::Object(r)) => from(r).unwrap_or_default(),
        Some(Value::String(s)) => s.trim().to_string(),
        _ => String::new(),
    }
}

fn url_of(v: &Value) -> String {
    let Some(body) = v.as_object() else {
        return String::new();
    };
    let pick = |m: &Map<String, Value>| -> Option<String> {
        for k in ["url", "dingtalkOpenUrl"] {
            if let Some(s) = m
                .get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_string());
            }
        }
        m.get("dingtalkOpenLink")
            .and_then(|l| l.get("url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if let Some(Value::Object(r)) = body.get("result") {
        if let Some(u) = pick(r) {
            return u;
        }
    }
    pick(body).unwrap_or_default()
}

fn attach_url(body: &mut Map<String, Value>, url: &str) {
    let fill = |m: &mut Map<String, Value>| {
        m.insert("url".into(), json!(url));
        m.insert("dingtalkOpenUrl".into(), json!(url));
        m.insert("dingtalkOpenLinkText".into(), json!(OPEN_LINK_TEXT));
        m.insert(
            "dingtalkOpenMarkdownLink".into(),
            json!(format!("[{OPEN_LINK_TEXT}]({url})")),
        );
        m.insert(
            "dingtalkOpenLink".into(),
            json!({ "title": OPEN_LINK_TEXT, "url": url, "description": OPEN_LINK_DESC }),
        );
    };
    fill(body);
    if let Some(Value::Object(r)) = body.get_mut("result") {
        fill(r);
    }
}

impl DingTalkBot {
    /// dws `enrichReportCreateWithDetailURL`：回执里没有 url 时按 reportId 查详情取 `result.url`。
    async fn report_enrich_url(&self, data: Value) -> Value {
        let Value::Object(mut body) = data else {
            return data;
        };
        let u = url_of(&Value::Object(body.clone()));
        if !u.is_empty() {
            attach_url(&mut body, &u);
            return Value::Object(body);
        }
        let id = report_id_of(&body);
        if id.is_empty() {
            body.insert(
                "urlLookupError".into(),
                json!("create response did not include reportId"),
            );
            return Value::Object(body);
        }
        let d = self
            .read(P, "get_report_entry_details", json!({ "report_id": id }))
            .await;
        if !d.ok {
            body.insert("urlLookupError".into(), json!(d.error.unwrap_or_default()));
            return Value::Object(body);
        }
        let u = url_of(d.data.as_ref().unwrap_or(&Value::Null));
        if u.is_empty() {
            body.insert(
                "urlLookupError".into(),
                json!("detail response did not include result.url"),
            );
        } else {
            attach_url(&mut body, &u);
        }
        Value::Object(body)
    }

    /// 列出我收到的日志（dws `report +inbox-list`，兼容 `report inbox list` / 废弃别名 `report list`）
    /// → `report/get_received_report_list`。
    ///
    /// 时间必须是 RFC3339，结束晚于开始且跨度 ≤180 天；严格校验 reportId 与分页证据，续页游标必须前进。
    /// 返回 `{count, reports[{reportId, templateName, creatorName, creatorUserId, createTime, modifiedTime}], complete, nextCursor?}`。
    pub async fn report_inbox_list(&self, o: ReportInboxListOptions) -> ApiResult {
        let (cursor, size) = (o.cursor.unwrap_or(0), o.size.unwrap_or(20));
        let tool = "get_received_report_list";
        let args = (|| {
            validate_page(cursor, size)?;
            let (s, e) = validate_range("start", &o.start, "end", &o.end, MAX_INBOX_DAYS)?;
            let mut a = json!({ "startTime": s, "endTime": e, "cursor": cursor, "size": size });
            if !o.sender_user_ids.is_empty() {
                a["senderUserIds"] = json!(o.sender_user_ids);
            }
            Ok(a)
        })();
        let args = match args {
            Ok(a) => a,
            Err(e) => return ApiResult::err(&e),
        };
        self.report_entries_page(tool, args, cursor).await
    }

    async fn report_entries_page(&self, tool: &str, args: Value, cursor: i64) -> ApiResult {
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        match project_entries(&data).and_then(|(rows, page)| {
            check_continuation(&page, cursor)?;
            Ok(page_payload(rows, page))
        }) {
            Ok(p) => done(P, tool, p),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 列出我发出的日志（dws `report +outbox-list`，兼容 `report outbox list` / 废弃别名 `report sent`、`report created`）
    /// → `report/get_send_report_list`。
    ///
    /// 不传创建时间时默认“今天 23:59:59（东八区）往前 20 天”；创建 / 修改时间窗都不能超过 20 天，
    /// 修改时间必须成对提供。返回结构同 [`DingTalkBot::report_inbox_list`]。
    pub async fn report_outbox_list(&self, o: ReportOutboxListOptions) -> ApiResult {
        let (cursor, size) = (o.cursor.unwrap_or(0), o.size.unwrap_or(20));
        let tool = "get_send_report_list";
        let args = (|| {
            validate_page(cursor, size)?;
            if o.modified_start.is_some() != o.modified_end.is_some() {
                return Err(verr("--modified-start 与 --modified-end 必须同时提供"));
            }
            let today_end = {
                let now = chrono::Utc::now().with_timezone(&cst());
                now.date_naive()
                    .and_hms_opt(23, 59, 59)
                    .and_then(|n| chrono::TimeZone::from_local_datetime(&cst(), &n).single())
                    .unwrap_or(now)
            };
            let sv = o.start.clone().unwrap_or_else(|| {
                (today_end - chrono::Duration::days(MAX_OUTBOX_DAYS)).to_rfc3339()
            });
            let ev = o.end.clone().unwrap_or_else(|| today_end.to_rfc3339());
            let (s, e) = validate_range("start", &sv, "end", &ev, MAX_OUTBOX_DAYS)?;
            let mut a = json!({ "cursor": cursor, "size": size, "startTime": s, "endTime": e });
            if let (Some(ms), Some(me)) = (&o.modified_start, &o.modified_end) {
                let (ms, me) =
                    validate_range("modified-start", ms, "modified-end", me, MAX_OUTBOX_DAYS)?;
                a["modifiedStartTime"] = json!(ms);
                a["modifiedEndTime"] = json!(me);
            }
            if let Some(n) = o
                .template_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                a["report_template_name"] = json!(n);
            }
            Ok(a)
        })();
        let args = match args {
            Ok(a) => a,
            Err(e) => return ApiResult::err(&e),
        };
        self.report_entries_page(tool, args, cursor).await
    }

    /// 按名称搜索可用日志模板（dws `report +template-search`）→ `report/get_available_report_templates`，
    /// 本地按名称不区分大小写包含匹配。返回 `{count, templates[{templateId, name, lastModifiedTime}]}`。
    pub async fn report_template_search(&self, query: &str) -> ApiResult {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return ApiResult::invalid("--query 不能为空");
        }
        let tool = "get_available_report_templates";
        let r = self.read(P, tool, json!({})).await;
        if !r.ok {
            return r;
        }
        match project_templates(r.data.as_ref().unwrap_or(&Value::Null)) {
            Ok(all) => {
                let m: Vec<Value> = all
                    .into_iter()
                    .filter(|t| {
                        t["name"]
                            .as_str()
                            .is_some_and(|n| n.to_lowercase().contains(&q))
                    })
                    .collect();
                done(P, tool, json!({ "count": m.len(), "templates": m }))
            }
            Err(e) => fail(P, tool, e),
        }
    }

    /// 读取我最近提交的一篇日志详情（dws `report +report-latest`）。
    ///
    /// 默认时间窗为调用时刻往前 20 天（也可成对指定 `start` / `end`）；按每页 20 条、最多 10 页
    /// 遍历 `report/get_send_report_list` 的全部候选（重复 reportId 且 createTime 相同可去重），
    /// 取唯一最大 createTime 的 reportId，再用 `report/get_report_entry_details` 精确读回。
    /// 返回 `{report: {reportId, title, templateName, creatorName, createTime, modifiedTime, fields[]}}`。
    pub async fn report_latest(&self, o: ReportLatestOptions) -> ApiResult {
        const LIST: &str = "get_send_report_list";
        if o.start.is_some() != o.end.is_some() {
            return ApiResult::invalid("--start 与 --end 必须同时提供");
        }
        let (start, end) = match (&o.start, &o.end) {
            (Some(s), Some(e)) => match validate_range("start", s, "end", e, MAX_OUTBOX_DAYS) {
                Ok(v) => v,
                Err(e) => return ApiResult::err(&e),
            },
            _ => {
                let now = chrono::Utc::now().timestamp_millis();
                (now - MAX_OUTBOX_DAYS * DAY_MS, now)
            }
        };
        let mut base = json!({ "size": LATEST_PAGE_SIZE, "startTime": start, "endTime": end });
        if let Some(k) = o
            .keyword
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            base["report_template_name"] = json!(k);
        }
        let fut =
            async {
                let mut entries: Vec<Value> = Vec::new();
                let mut seen: HashMap<String, Option<i64>> = HashMap::new();
                let mut cursor = 0i64;
                let mut finished = false;
                for _ in 0..LATEST_MAX_PAGES {
                    let mut a = base.clone();
                    a["cursor"] = json!(cursor);
                    let r = self.read(P, LIST, a).await;
                    if !r.ok {
                        return Err(r);
                    }
                    let data = r.data.unwrap_or(Value::Null);
                    let (rows, page) = project_entries(&data)
                        .and_then(|x| check_continuation(&x.1, cursor).map(|_| x))
                        .map_err(|e| fail(P, LIST, e))?;
                    for row in rows {
                        let id = row["reportId"].as_str().unwrap_or_default().to_string();
                        let created = row.get("createTime").and_then(as_int);
                        if let Some(prev) = seen.get(&id) {
                            if *prev != created {
                                return Err(fail(
                                    P,
                                    LIST,
                                    rerr(
                                        "conflicting_duplicate_item",
                                        "Report 候选分页中的重复 reportId 具有冲突 createTime",
                                    ),
                                ));
                            }
                            continue;
                        }
                        if entries.len() >= LATEST_MAX_ITEMS {
                            return Err(fail(
                                P,
                                LIST,
                                rerr("latest_item_limit_reached", "最新日志候选超过有界条数上限"),
                            ));
                        }
                        seen.insert(id, created);
                        entries.push(row);
                    }
                    if !page.has_more {
                        finished = true;
                        break;
                    }
                    cursor = page.next.unwrap_or(cursor);
                }
                if !finished {
                    return Err(fail(P, LIST, rerr(
                    "latest_page_limit_reached",
                    "达到最新日志候选分页上限时服务端仍有后续页；拒绝从不完整集合宣称最新日志",
                )));
                }
                if entries.is_empty() {
                    return Err(ApiResult {
                        tool: Some(format!("{P}/{LIST}")),
                        ..ApiResult::invalid("所选时间窗内没有可验证的已发送日志")
                    });
                }
                let mut latest = (String::new(), 0i64, 0usize);
                for (i, e) in entries.iter().enumerate() {
                    let created = e
                        .get("createTime")
                        .and_then(as_int)
                        .filter(|c| *c > 0)
                        .ok_or_else(|| {
                            fail(
                                P,
                                LIST,
                                rerr(
                                    "missing_latest_order",
                                    "发件箱项目缺少正整数 createTime，不能证明哪一篇最新",
                                ),
                            )
                        })?;
                    let id = e["reportId"].as_str().unwrap_or_default().to_string();
                    if i == 0 || created > latest.1 {
                        latest = (id, created, 1);
                    } else if created == latest.1 {
                        latest.2 += 1;
                    }
                }
                if latest.2 != 1 {
                    return Err(fail(
                        P,
                        LIST,
                        rerr(
                            "ambiguous_latest_order",
                            "多篇日志具有相同的最高 createTime，不能确定唯一最新日志",
                        ),
                    ));
                }
                let id = latest.0;
                let d = self
                    .read(P, "get_report_entry_details", json!({ "report_id": id }))
                    .await;
                if !d.ok {
                    return Err(d);
                }
                project_detail(d.data.as_ref().unwrap_or(&Value::Null), &id)
                    .map(|detail| done(P, "get_report_entry_details", json!({ "report": detail })))
                    .map_err(|e| fail(P, "get_report_entry_details", e))
            };
        match tokio::time::timeout(std::time::Duration::from_secs(120), fut).await {
            Ok(Ok(r)) | Ok(Err(r)) => r,
            Err(_) => fail(P, LIST, rerr("timeout", "读取最新日志超过 2 分钟")),
        }
    }

    /// 列出我未发送的定时日志（dws `report +scheduled-list` / `report scheduled list`）
    /// → `report/get_scheduled_reports`。success 兼容字符串 "true"，scheduledSendTime（毫秒字符串）投影为整数。
    /// 返回 `{count, reports[{reportId, scheduledSendTime, title, templateId, templateName}], complete, nextCursor?}`。
    pub async fn report_scheduled_list(&self, cursor: Option<i64>, size: Option<i64>) -> ApiResult {
        let (cursor, size) = (cursor.unwrap_or(0), size.unwrap_or(20));
        if let Err(e) = validate_page(cursor, size) {
            return ApiResult::err(&e);
        }
        let tool = "get_scheduled_reports";
        let r = self
            .read(P, tool, json!({ "cursor": cursor, "size": size }))
            .await;
        if !r.ok {
            return r;
        }
        match project_scheduled(r.data.as_ref().unwrap_or(&Value::Null)).and_then(|(rows, page)| {
            check_continuation(&page, cursor)?;
            Ok(page_payload(rows, page))
        }) {
            Ok(p) => done(P, tool, p),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 取消一条未发送的定时日志（dws `report +scheduled-cancel` / `report scheduled cancel`）
    /// → `report/cancel_scheduled_report`。写操作。
    ///
    /// 回执必须 `cancelResult` 为 CANCELLED（本次已取消）或 ALREADY_SENT（已不在待发送状态，合法终态），
    /// 且回显的 reportId 与请求一致。返回 `{success, reportId, cancelResult}`。
    pub async fn report_scheduled_cancel(&self, report_id: &str) -> ApiResult {
        let id = report_id.trim().to_string();
        let args = required(&id, "report-id").map(|id| json!({ "reportId": id }));
        let r = self
            .write(
                WriteMeta::new("report.scheduled_cancel").to(json!({ "reportId": id })),
                P,
                "cancel_scheduled_report",
                args,
            )
            .await;
        post_write(r, |d| project_cancel(d, &id))
    }

    /// 获取当前用户可用的日志模板列表（dws `report template list`）→ `report/get_available_report_templates`，原样返回。
    pub async fn report_template_list(&self) -> ApiResult {
        self.read(P, "get_available_report_templates", json!({}))
            .await
    }

    /// 读取单个日志模板的字段定义（dws `report template get` / 废弃别名 `report template detail`）
    /// → `report/get_template_details_by_name`。
    pub async fn report_template_get(&self, name: &str) -> ApiResult {
        if name.trim().is_empty() {
            return ApiResult::invalid("--name 不能为空");
        }
        self.read(
            P,
            "get_template_details_by_name",
            json!({ "report_template_name": name }),
        )
        .await
    }

    /// 读取单份日志正文（dws `report entry get` / 废弃别名 `report detail`）→ `report/get_report_entry_details`。
    pub async fn report_entry_get(&self, report_id: &str) -> ApiResult {
        if report_id.trim().is_empty() {
            return ApiResult::invalid("--report-id 不能为空");
        }
        self.read(
            P,
            "get_report_entry_details",
            json!({ "report_id": report_id }),
        )
        .await
    }

    /// 读取单份日志的已读统计（dws `report entry stats` / 废弃别名 `report stats`）→ `report/get_report_statistics_by_id`。
    pub async fn report_entry_stats(&self, report_id: &str) -> ApiResult {
        if report_id.trim().is_empty() {
            return ApiResult::invalid("--report-id 不能为空");
        }
        self.read(
            P,
            "get_report_statistics_by_id",
            json!({ "report_id": report_id }),
        )
        .await
    }

    /// 按模板提交一份日志（dws `report entry submit` / 废弃别名 `report create`）→ `report/create_report`。写操作。
    ///
    /// contents 按 dws 规则校验并规范化（sort / type 转字符串、type 别名、type=1 用 markdown、其余用 origin）；
    /// 接收人必填。提交成功后若回执没有链接，按 reportId 查详情补 `url` / `dingtalkOpenUrl` /
    /// `dingtalkOpenMarkdownLink` / `dingtalkOpenLink`（查不到时写 `urlLookupError`）。
    /// 定时提交（`scheduled_send_time`）额外要求回执非空、success 为真且带 reportId，否则 `ok=false`
    /// （请求已到达服务端，效果未知，可用 [`DingTalkBot::report_scheduled_list`] 核对）。
    pub async fn report_entry_submit(&self, o: ReportSubmitOptions) -> ApiResult {
        let args = self.report_submit_args(&o);
        let scheduled = o
            .scheduled_send_time
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
        let r = self
            .write(
                WriteMeta::new("report.submit").to(
                    json!({ "templateId": o.template_id, "toUserIds": trim_list(&o.to_user_ids) }),
                ),
                P,
                "create_report",
                args,
            )
            .await;
        if !r.ok || r.dry_run || r.already_sent {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        if scheduled {
            let checked = (|| {
                let m = data.as_object().filter(|m| !m.is_empty()).ok_or_else(|| {
                    rerr(
                        "empty_tool_response",
                        "create_report 对定时创建返回空响应，无法证明已创建（过远的计划时间会被服务端静默拒绝且不创建）；先用 report_scheduled_list 核对",
                    )
                })?;
                require_success_scheduled(&data)?;
                if report_id_of(m).is_empty() {
                    return Err(rerr(
                        "missing_create_receipt",
                        "定时创建成功响应缺少稳定 reportId，无法证明已创建；用 report_scheduled_list 核对",
                    ));
                }
                Ok(())
            })();
            if let Err(e) = checked {
                return ApiResult {
                    ok: false,
                    error: Some(e.message.clone()),
                    error_code: e.code,
                    ..r
                };
            }
        }
        let enriched = self.report_enrich_url(data).await;
        ApiResult {
            data: Some(enriched),
            ..r
        }
    }

    fn report_submit_args(&self, o: &ReportSubmitOptions) -> DtResult<Value> {
        let tpl = o.template_id.trim();
        if tpl.is_empty() {
            return Err(verr(
                "--template-id 不能为空（用 report_template_list 获取合法 templateId）",
            ));
        }
        let mut contents = match o.contents_file.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(f) => {
                let abs = files::safe_input_path(&self.options().cwd, f)?;
                let meta = std::fs::metadata(&abs)
                    .map_err(|e| verr(format!("无法读取 contents 文件 {f}: {e}")))?;
                if !meta.is_file() {
                    return Err(verr(format!("contents 文件 {f} 不是普通文件")));
                }
                if meta.len() > CONTENTS_MAX_BYTES {
                    return Err(verr(format!("contents 文件 {f} 超过 10 MiB")));
                }
                let text = std::fs::read_to_string(&abs)
                    .map_err(|e| verr(format!("读取 contents 文件 {f} 失败: {e}")))?;
                let text = text.trim_start_matches('\u{feff}');
                if text.trim().is_empty() {
                    return Err(verr("contents 不能为空"));
                }
                serde_json::from_str::<Value>(text)
                    .map_err(|e| contents_err(format!("contents JSON 解析失败: {e}")))?
            }
            None => o
                .contents
                .clone()
                .ok_or_else(|| verr("contents 不能为空：请提供 contents 或 contents_file"))?,
        };
        let Some(arr) = contents.as_array_mut() else {
            return Err(contents_err("contents 必须是 JSON 数组"));
        };
        normalize_contents(arr)?;
        let to = trim_list(&o.to_user_ids);
        if to.is_empty() {
            return Err(verr(
                "--to-user-ids 不能为空：无接收人的提交服务端仍返回成功，但日志对任何人都不可见",
            ));
        }
        let dd_from = o
            .dd_from
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("dws");
        let mut a = json!({
            "templateId": tpl,
            "contents": contents,
            "ddFrom": dd_from,
            "toChat": o.to_chat,
            "toUserIds": to,
        });
        if let Some(t) = o
            .scheduled_send_time
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parse_flex_millis("scheduled-send-time", t)?;
            a["scheduledSendTime"] = json!(t);
        }
        Ok(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contents_normalized() {
        let mut v =
            vec![json!({"key":" 今日 ","sort":0,"content":"x","contentType":"TEXT","type":"text"})];
        normalize_contents(&mut v).unwrap();
        assert_eq!(
            v[0],
            json!({"key":"今日","sort":"0","content":"x","contentType":"markdown","type":"1"})
        );
        let mut bad =
            vec![json!({"key":"a","sort":"x","content":"","contentType":"origin","type":2})];
        assert!(normalize_contents(&mut bad).is_err());
        let mut odd =
            vec![json!({"key":"a","sort":"1","content":"","contentType":"raw","type":16})];
        normalize_contents(&mut odd).unwrap();
        assert_eq!(odd[0]["type"], "16");
        assert_eq!(odd[0]["contentType"], "origin");
    }

    #[test]
    fn pagination_rules() {
        let d = json!({"success":true,"result":{"report_list":[{"report_id":"r1","create_time":5}],"hasMore":true,"nextCursor":3}});
        let (rows, p) = project_entries(&d).unwrap();
        assert_eq!(rows[0], json!({"reportId":"r1","createTime":5}));
        assert!(p.has_more && p.next == Some(3));
        assert!(check_continuation(&p, 3).is_err());
        let d = json!({"success":true,"result":[],"hasMore":false,"cursor":9});
        assert!(!project_entries(&d).unwrap().1.has_more);
        let d = json!({"success":true,"result":[]});
        assert!(project_entries(&d).is_err());
    }
}
