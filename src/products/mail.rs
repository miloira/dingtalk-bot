//! dws `mail` 产品（邮箱）的原生移植。
//!
//! 移植来源：
//! - `internal/shortcut/mail/{mail,reads,writes,common}.go`（`+thread-list` `+message` `+draft-create` 等快捷命令）；
//! - `internal/shortcut/smart/{triage_mail,recent_mail,search_mail,unread_mail,find_mail_user,mail_strict}.go`
//!   （`dws mail +triage` / `+recent-mail` / `+search-mail` / `+unread-mail` / `+find-mail-user`）；
//! - `internal/helpers/{mail,mail_user,mail_user_batch}.go`（`dws mail mailbox|message|draft|thread|folder|tag|user|
//!   attachment|template|contact|auto-reply|rule|allow-list|block-list|calendar|calendar-event|sent-message ...`）。
//!
//! 快捷命令和原子命令调用同一个工具、参数一致时合并成一个方法（例如 `+thread-list` 与 `thread list`），
//! 返回快捷命令的严格校验投影，并在 `data.raw` 里保留原始响应；方法注释里标了对应的全部 dws 命令。
//!
//! 只读方法走 [`DingTalkBot::read`]（不受 dry_run 影响）；写操作走 [`DingTalkBot::write`]（受 dry_run 控制、写日志）。
//! 本地文件（附件上传、附件下载、EML 导出）只接受 `options().cwd` 内的相对路径。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::files;
use crate::dingtalk::{DtError, DtResult, ErrorKind};
use crate::guards::StrList;

const P: &str = "mail";
/// 附件上传 / 下载的 HTTP 超时（dws `filePutFlowTimeout` / 下载 10 分钟）。
const MAIL_HTTP_TIMEOUT: Duration = Duration::from_secs(600);
/// 批量读邮件时同时在途的请求数。
const MAIL_READ_CONCURRENCY: usize = 4;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `mail_thread_list` 选项（`+thread-list` / `thread list`）。
#[derive(Debug, Clone, Default)]
pub struct MailThreadListOptions {
    /// 会话所属邮箱地址（必填）
    pub email: String,
    /// 邮件文件夹 ID，不是文件夹名称（必填）
    pub folder: String,
    /// 本次列出的会话数，1-100，默认 20
    pub limit: Option<u32>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 开始 UTC 时间（RFC3339，如 2024-01-01T00:00:00Z）
    pub start: Option<String>,
    /// 结束 UTC 时间（RFC3339），不能早于 start
    pub end: Option<String>,
    /// 是否按时间升序；None 由服务端默认排序
    pub ascending: Option<bool>,
}

/// `mail_user_search` 选项（`+user-search` / `user search`）。
#[derive(Debug, Clone, Default)]
pub struct MailUserSearchOptions {
    /// 搜索关键词；显式提供时不能为空（未提供 employee_no 时必填）
    pub keyword: Option<String>,
    /// 按工号精确搜索；显式提供时不能为空
    pub employee_no: Option<String>,
    /// 搜索目标邮箱地址
    pub email: Option<String>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 每页数量 1-100
    pub limit: Option<u32>,
}

/// `mail_send` 选项（`message send`）。
#[derive(Debug, Clone, Default)]
pub struct MailSendOptions {
    /// 发件人邮箱（必填）
    pub from: String,
    /// 收件人（必填；每项可再用英文逗号分隔）
    pub to: Vec<String>,
    /// 抄送人
    pub cc: Vec<String>,
    /// 邮件标题（必填）
    pub subject: String,
    /// 邮件正文（必填）；有内联图片时可用 `[inline:文件名]` 占位
    pub content: String,
    /// 普通附件路径（工作目录内的相对路径）
    pub attachments: Vec<String>,
    /// 内联图片路径（jpg/jpeg/png/gif/webp/bmp/svg）
    pub inline_attachments: Vec<String>,
}

/// `mail_reply` / `mail_reply_all` / `mail_forward` 选项（`message reply|reply-all|forward`）。
#[derive(Debug, Clone, Default)]
pub struct MailReplyOptions {
    /// 发件人邮箱（必填）
    pub from: String,
    /// 被回复 / 转发的邮件 ID（必填）
    pub id: String,
    /// 收件人；reply 按 dws 以逗号拼成字符串放进 `to`，reply-all / forward 放进 `toRecipients`
    pub to: Vec<String>,
    /// 标题
    pub subject: Option<String>,
    /// 正文 / 转发附言
    pub content: Option<String>,
    /// 普通附件路径
    pub attachments: Vec<String>,
    /// 内联图片路径
    pub inline_attachments: Vec<String>,
}

/// `mail_draft_create` / `mail_draft_update` 选项（`draft create|update`）。
#[derive(Debug, Clone, Default)]
pub struct MailDraftOptions {
    /// 发件人邮箱（必填）
    pub from: String,
    /// 收件人
    pub to: Vec<String>,
    /// 抄送人
    pub cc: Vec<String>,
    /// 标题（create 必填）
    pub subject: Option<String>,
    /// 正文
    pub content: Option<String>,
    /// 普通附件路径
    pub attachments: Vec<String>,
    /// 内联图片路径
    pub inline_attachments: Vec<String>,
}

/// `mail_draft_create_verified` 选项（`+draft-create`）。
#[derive(Debug, Clone, Default)]
pub struct MailDraftCreateOptions {
    /// 发件邮箱（必填）
    pub from: String,
    /// 收件邮箱（每项可逗号分隔）
    pub to: Vec<String>,
    /// 抄送邮箱
    pub cc: Vec<String>,
    /// 草稿主题（必填）
    pub subject: String,
    /// 草稿正文；None 不传
    pub body: Option<String>,
}

/// `mail_draft_edit` 选项（`+draft-edit`）。Some = 显式修改该字段。
#[derive(Debug, Clone, Default)]
pub struct MailDraftEditOptions {
    /// 发件邮箱（必填）
    pub from: String,
    /// 草稿 messageId（必填）
    pub id: String,
    /// 新收件邮箱
    pub to: Option<Vec<String>>,
    /// 新抄送邮箱
    pub cc: Option<Vec<String>>,
    /// 新主题
    pub subject: Option<String>,
    /// 新正文
    pub body: Option<String>,
}

/// `mail_template_create` 选项（`template create`）。
#[derive(Debug, Clone, Default)]
pub struct MailTemplateOptions {
    /// 用户邮箱地址（必填）
    pub email: String,
    /// 模板名称（create 必填）
    pub name: Option<String>,
    /// 模板标题（create 必填）
    pub subject: Option<String>,
    /// 模板正文（create 必填）
    pub content: Option<String>,
    /// 模板发件人
    pub from: Option<String>,
    /// 模板收件人
    pub to: Vec<String>,
    /// 模板抄送人
    pub cc: Vec<String>,
    /// 是否草稿模板（仅 create；只有草稿模板后续可更新）
    pub is_draft: bool,
}

/// `mail_template_create_verified` / `mail_template_update_verified` 选项（`+template-create` / `+template-update`）。
#[derive(Debug, Clone, Default)]
pub struct MailTemplateVerifiedOptions {
    /// 模板所属邮箱（必填）
    pub email: String,
    /// 模板 ID（仅 update 必填）
    pub id: Option<String>,
    /// 模板名称（create 必填）
    pub name: Option<String>,
    /// 主题（create 必填）
    pub subject: Option<String>,
    /// 正文（create 必填）
    pub body: Option<String>,
    /// 是否草稿模板（仅 create；None = 默认 false 且不要求读回证据）
    pub is_draft: Option<bool>,
}

/// 邮件联系人字段（`contact create|update`）。
#[derive(Debug, Clone, Default)]
pub struct MailContactOptions {
    /// 联系人邮箱（create 必填）
    pub contact_email: Option<String>,
    /// 名
    pub first_name: Option<String>,
    /// 中间名
    pub middle_name: Option<String>,
    /// 姓
    pub last_name: Option<String>,
    /// 显示名称
    pub display_name: Option<String>,
}

/// 自动回复配置（`auto-reply update`）。
#[derive(Debug, Clone, Default)]
pub struct MailAutoReplyOptions {
    /// 是否启用
    pub enabled: bool,
    /// 开始时间，格式 `YYYY/MM/DD HH:MM:SS +ZZZZ`（必填）
    pub start: String,
    /// 结束时间（必填）
    pub end: String,
    /// `contact`（仅联系人）| `all`（所有人）（必填）
    pub scope: String,
    /// 自动回复内容（必填）
    pub content: String,
}

/// 收信规则（`rule create|update`）。
#[derive(Debug, Clone, Default)]
pub struct MailRuleOptions {
    /// 规则名称（必填）
    pub name: String,
    /// 是否启用
    pub enabled: bool,
    /// 规则条件 JSON 数组；None 不传（update 时表示命中所有邮件）
    pub conditions: Option<Value>,
    /// 规则动作 JSON 数组（必填）
    pub actions: Value,
}

/* ------------------------------------------------------------------ */
/* 通用工具                                                            */
/* ------------------------------------------------------------------ */

fn tool_name(tool: &str) -> String {
    format!("{P}/{tool}")
}

fn fail(tool: &str, e: DtError) -> ApiResult {
    ApiResult {
        tool: Some(tool_name(tool)),
        ..ApiResult::err(&e)
    }
}

fn done(tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: Some(tool_name(tool)),
        ..Default::default()
    }
}

fn required(v: &str, name: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(DtError::validation(format!("{name} 不能为空")))
    } else {
        Ok(t.to_string())
    }
}

/// 非空（去空格后）才保留。
fn nonempty(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// dws `parseRecipients` / `mailRecipients`：每项再按英文逗号拆分，去空格，丢弃空项。
fn recipients(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn ctx(prefix: &str, e: DtError) -> DtError {
    DtError {
        message: format!("{prefix}: {}", e.message),
        ..e
    }
}

fn check_size(v: u32, name: &str) -> DtResult<u32> {
    if (1..=100).contains(&v) {
        Ok(v)
    } else {
        Err(DtError::validation(format!("{name} 必须在 1-100 之间")))
    }
}

/// `--action` 校验（dws `validateMailboxThreadAction` / batch-update）。
fn check_action(action: &str, tags: &[String], tag_flag: &str) -> DtResult<String> {
    let a = action.trim();
    if !["markRead", "markUnread", "addTags", "removeTags"].contains(&a) {
        return Err(DtError::validation(format!(
            "action 必须为 markRead、markUnread、addTags 或 removeTags，收到: {a}"
        )));
    }
    if (a == "addTags" || a == "removeTags") && tags.is_empty() {
        return Err(DtError::validation(format!(
            "action={a} 时 {tag_flag} 不能为空"
        )));
    }
    Ok(a.to_string())
}

/* ---------------- 严格响应校验（dws shortcut/mail/common.go） ---------------- */

fn resp_err(op: &str, reason: &str, msg: impl Into<String>) -> DtError {
    DtError::api(format!("{op}: {}", msg.into())).with_code(reason)
}

fn lookup<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = v;
    for seg in path.split('.') {
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur)
}

/// dws `mailFirstString`：第一个去空格后非空的字符串字段（已去空格）。
fn first_str(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| {
            v.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_string()
}

/// dws `searchMailFirstAny`：第一个非 null、非空字符串的字段。
fn first_any(v: &Value, keys: &[&str]) -> Value {
    for k in keys {
        match v.get(*k) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.trim().is_empty() => {}
            Some(Value::String(s)) => return json!(s.trim()),
            Some(x) => return x.clone(),
        }
    }
    Value::Null
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s == "true" => Some(true),
        Value::String(s) if s == "false" => Some(false),
        _ => None,
    }
}

/// dws `mailRequireSuccess`：只接受 `success: true` 或 `"true"`。
fn require_success(data: &Value, op: &str) -> DtResult<()> {
    let Some(o) = data.as_object().filter(|o| !o.is_empty()) else {
        return Err(resp_err(
            op,
            "empty_tool_response",
            "服务返回空响应，无法证明调用成功或结果确实为空",
        ));
    };
    match o.get("success") {
        Some(Value::Bool(true)) => return Ok(()),
        Some(Value::String(s)) if s == "true" => return Ok(()),
        None => return Err(resp_err(op, "missing_success", "响应缺少 success 业务状态")),
        _ => {}
    }
    let mut m = first_str(data, &["errorMessage", "errorMsg", "message", "error"]);
    if m.is_empty() {
        m = "服务未明确返回成功状态".into();
    }
    Err(resp_err(op, "remote_failure", m))
}

fn require_collection(data: &Value, op: &str, path: &str) -> DtResult<Vec<Value>> {
    require_success(data, op)?;
    let Some(v) = lookup(data, path) else {
        return Err(resp_err(
            op,
            "missing_collection",
            format!("成功响应缺少 {path} 数组；不能把未知响应结构当作空结果"),
        ));
    };
    let Some(a) = v.as_array() else {
        return Err(resp_err(
            op,
            "malformed_collection",
            format!("响应 {path} 应为数组"),
        ));
    };
    for (i, it) in a.iter().enumerate() {
        if !it.as_object().is_some_and(|o| !o.is_empty()) {
            return Err(resp_err(
                op,
                "malformed_item",
                format!("响应 {path}[{i}] 不是非空对象"),
            ));
        }
    }
    Ok(a.clone())
}

fn require_object(data: &Value, op: &str, path: &str) -> DtResult<Value> {
    require_success(data, op)?;
    match lookup(data, path) {
        None | Some(Value::Null) => Err(resp_err(
            op,
            "missing_result",
            format!("成功响应缺少非空 {path} 对象"),
        )),
        Some(v) if v.as_object().is_some_and(|o| !o.is_empty()) => Ok(v.clone()),
        Some(_) => Err(resp_err(
            op,
            "malformed_result",
            format!("响应 {path} 应为非空对象"),
        )),
    }
}

fn require_identity(obj: &Value, op: &str, expected: &str, keys: &[&str]) -> DtResult<()> {
    let actual = first_str(obj, keys);
    if actual.is_empty() {
        return Err(resp_err(op, "missing_stable_id", "业务对象缺少稳定 ID"));
    }
    if !expected.is_empty() && actual != expected {
        return Err(resp_err(
            op,
            "identity_mismatch",
            "业务对象 ID 与请求目标不一致",
        ));
    }
    Ok(())
}

fn validate_rows(items: &[Value], op: &str, keys: &[&str]) -> DtResult<()> {
    let numeric_ok = keys.contains(&"email");
    for (i, it) in items.iter().enumerate() {
        let valid = !first_str(it, keys).is_empty()
            || (numeric_ok && it.get("id").is_some_and(Value::is_number));
        if !valid {
            return Err(resp_err(
                op,
                "missing_item_identity",
                format!("结果第 {i} 项缺少稳定 ID"),
            ));
        }
    }
    Ok(())
}

/// dws `mailProjectValue`：Ok(None) = 跳过该候选字段。
fn project_value(op: &str, out: &str, v: &Value) -> DtResult<Option<Value>> {
    match (out, v) {
        (_, Value::Null) => Ok(None),
        ("email", Value::String(s)) => Ok((!s.trim().is_empty()).then(|| json!(s.trim()))),
        ("email", _) => Err(resp_err(
            op,
            "malformed_item_identity",
            "邮箱用户 email 必须是字符串",
        )),
        ("userId", Value::String(s)) => Ok((!s.trim().is_empty()).then(|| json!(s.trim()))),
        ("userId", Value::Number(_)) => Ok(Some(v.clone())),
        ("userId", _) => Err(resp_err(
            op,
            "malformed_item_identity",
            "邮箱用户 userId 必须是字符串或数字",
        )),
        (_, Value::String(s)) if s.trim().is_empty() => Ok(None),
        _ => Ok(Some(v.clone())),
    }
}

type Fields<'a> = &'a [(&'a str, &'a [&'a str])];

fn project_collection(
    data: &Value,
    op: &str,
    path: &str,
    identity: &[&str],
    fields: Fields,
) -> DtResult<Vec<Value>> {
    let items = require_collection(data, op, path)?;
    validate_rows(&items, op, identity)?;
    let mut out = Vec::with_capacity(items.len());
    for it in &items {
        let mut row = Map::new();
        for (name, cands) in fields {
            for c in *cands {
                if let Some(v) = it.get(*c).filter(|v| !v.is_null()) {
                    if let Some(pv) = project_value(op, name, v)? {
                        row.insert((*name).into(), pv);
                        break;
                    }
                }
            }
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `mailPage`：返回 (complete, nextCursor)。
fn page(data: &Value, op: &str, prefix: &str, current: Option<&str>) -> DtResult<(bool, String)> {
    let container = if prefix.is_empty() {
        data
    } else {
        let Some(v) = lookup(data, prefix) else {
            return Err(resp_err(
                op,
                "missing_pagination",
                "分页响应缺少已审核的分页对象",
            ));
        };
        if !v.is_object() {
            return Err(resp_err(op, "malformed_pagination", "分页容器不是对象"));
        }
        v
    };
    let Some(next) = container.get("nextCursor").and_then(Value::as_str) else {
        return Err(resp_err(
            op,
            "missing_pagination",
            "响应缺少字符串 nextCursor，无法证明结果是否完整",
        ));
    };
    let n = next.trim();
    let terminal = n.is_empty() || n == "$";
    let cur = current.unwrap_or_default().trim();
    let stalled = !cur.is_empty() && n == cur;
    if let Some(raw) = container.get("hasMore") {
        let Some(has_more) = as_bool(raw) else {
            return Err(resp_err(op, "malformed_pagination", "hasMore 应为布尔值"));
        };
        if has_more && terminal {
            return Err(resp_err(
                op,
                "missing_next_cursor",
                "hasMore=true 但 nextCursor 为空",
            ));
        }
        if !has_more && !terminal {
            return Err(resp_err(
                op,
                "conflicting_pagination",
                "hasMore=false 但 nextCursor 非空",
            ));
        }
        if !has_more {
            return Ok((true, String::new()));
        }
    } else if terminal {
        return Ok((true, String::new()));
    }
    if stalled {
        return Err(resp_err(
            op,
            "stalled_pagination",
            "服务端返回了与当前请求相同的 nextCursor",
        ));
    }
    Ok((false, next.to_string()))
}

/// dws `mailCollectionPayload` + 原始响应。
fn page_payload(
    collection: &str,
    items: Vec<Value>,
    complete: bool,
    next: String,
    raw: Value,
) -> Value {
    let mut p = Map::new();
    p.insert("count".into(), json!(items.len()));
    p.insert(collection.into(), Value::Array(items));
    p.insert("complete".into(), json!(complete));
    if !complete {
        p.insert("nextCursor".into(), json!(next));
    }
    p.insert("raw".into(), raw);
    Value::Object(p)
}

fn list_payload(collection: &str, items: Vec<Value>, raw: Value) -> Value {
    json!({ "count": items.len(), collection: items, "raw": raw })
}

/// dws `mailMailboxAddresses`。
fn mailbox_addresses(data: &Value) -> DtResult<Vec<String>> {
    const OP: &str = "mail/list_user_mailboxes";
    require_success(data, OP)?;
    let mut selected: Option<(&str, &Value)> = None;
    for path in [
        "emailAccounts",
        "result.emailAccounts",
        "data.emailAccounts",
    ] {
        if let Some(v) = lookup(data, path) {
            if let Some((p, _)) = selected {
                return Err(resp_err(
                    OP,
                    "conflicting_collection",
                    format!("响应同时包含 {p} 与 {path}，无法选择唯一邮箱集合"),
                ));
            }
            selected = Some((path, v));
        }
    }
    let Some((path, v)) = selected else {
        return Err(resp_err(
            OP,
            "missing_collection",
            "成功响应缺少 emailAccounts 数组；不能把未知响应结构当作空结果",
        ));
    };
    let Some(a) = v.as_array() else {
        return Err(resp_err(
            OP,
            "malformed_collection",
            format!("响应 {path} 应为数组"),
        ));
    };
    let mut out = Vec::new();
    for (i, it) in a.iter().enumerate() {
        let addr = match it {
            Value::String(s) => s.trim().to_string(),
            Value::Object(o) => match o.get("email") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.trim().to_string(),
                Some(_) => {
                    return Err(resp_err(
                        OP,
                        "malformed_item",
                        format!("响应 {path}[{i}].email 必须是字符串"),
                    ))
                }
            },
            _ => {
                return Err(resp_err(
                    OP,
                    "malformed_item",
                    format!("响应 {path}[{i}] 必须是邮箱字符串或含 email 的对象"),
                ))
            }
        };
        if addr.is_empty() {
            return Err(resp_err(
                OP,
                "missing_item_identity",
                format!("响应 {path}[{i}] 缺少非空邮箱地址"),
            ));
        }
        out.push(addr);
    }
    Ok(out)
}

/// dws `smartMailRows`：集合 + 每项稳定 ID。
fn rows_with_id(data: &Value, op: &str, path: &str, keys: &[&str]) -> DtResult<Vec<Value>> {
    let items = require_collection(data, op, path)?;
    for (i, it) in items.iter().enumerate() {
        if first_str(it, keys).is_empty() {
            return Err(resp_err(
                op,
                "missing_item_identity",
                format!("结果第 {i} 项缺少稳定 ID"),
            ));
        }
    }
    Ok(items)
}

/// dws `smartMailSearchRows`：识别 total=0 时唯一的空占位对象。
fn search_rows(data: &Value, op: &str) -> DtResult<Vec<Value>> {
    let items = require_collection(data, op, "messages")?;
    let total = match data.get("total") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.parse::<i64>().ok(),
        _ => None,
    };
    let next = data.get("nextCursor").and_then(Value::as_str);
    if total == Some(0) && next.is_some_and(|n| n.is_empty() || n == "$") {
        if items.is_empty() {
            return Ok(items);
        }
        let sentinel = |it: &Value| {
            it.as_object().is_some_and(|o| {
                !o.is_empty()
                    && o.iter().all(|(k, v)| {
                        [
                            "toRecipients",
                            "ccRecipients",
                            "bccRecipients",
                            "replyTo",
                            "tags",
                        ]
                        .contains(&k.as_str())
                            && v.is_null()
                    })
            })
        };
        if items.len() == 1 && sentinel(&items[0]) {
            return Ok(vec![]);
        }
        return Err(resp_err(
            op,
            "conflicting_empty_result",
            "total=0 的搜索响应包含真实或未审核的消息对象",
        ));
    }
    if total.is_some_and(|t| t < 0) {
        return Err(resp_err(op, "invalid_total", "邮件搜索 total 不能为负数"));
    }
    for (i, it) in items.iter().enumerate() {
        if first_str(it, &["id"]).is_empty() {
            return Err(resp_err(
                op,
                "missing_item_identity",
                format!("结果第 {i} 项缺少稳定 ID"),
            ));
        }
    }
    Ok(items)
}

fn name_addr(name: &str, addr: &str) -> Option<String> {
    match (name.is_empty(), addr.is_empty()) {
        (false, false) => Some(format!("{name} <{addr}>")),
        (true, false) => Some(addr.to_string()),
        (false, true) => Some(name.to_string()),
        (true, true) => None,
    }
}

/// dws `searchMailFrom`。
fn mail_from(m: &Value) -> DtResult<Value> {
    const OP: &str = "mail/search_emails";
    let raw = m.get("from");
    match raw {
        Some(Value::String(s)) if !s.trim().is_empty() => return Ok(json!(s.trim())),
        Some(Value::String(_)) | None => {}
        Some(v @ Value::Object(_)) => {
            let name = first_str(v, &["name", "displayName"]);
            let addr = first_str(v, &["email", "emailAddress", "address"]);
            return name_addr(&name, &addr)
                .map(Value::String)
                .ok_or_else(|| resp_err(OP, "malformed_sender", "from 对象缺少姓名或邮箱"));
        }
        Some(Value::Null) => return Err(resp_err(OP, "malformed_sender", "from 不能为 null")),
        Some(_) => return Err(resp_err(OP, "malformed_sender", "from 字段类型错误")),
    }
    let s = first_str(m, &["sender", "fromAddress", "fromName", "fromEmail"]);
    if !s.is_empty() {
        return Ok(json!(s));
    }
    if raw.is_some() {
        return Err(resp_err(OP, "malformed_sender", "from 不能为空"));
    }
    Err(resp_err(OP, "missing_sender", "消息缺少可验证的发件人字段"))
}

/// dws `recentMailSenders`。
fn thread_senders(t: &Value) -> DtResult<Value> {
    const OP: &str = "mail/list_mailbox_threads";
    match t.get("senders") {
        Some(Value::Array(a)) if !a.is_empty() => {
            let mut names = Vec::new();
            for (i, it) in a.iter().enumerate() {
                if !it.as_object().is_some_and(|o| !o.is_empty()) {
                    return Err(resp_err(
                        OP,
                        "malformed_sender",
                        format!("senders[{i}] 不是非空对象"),
                    ));
                }
                let name = first_str(it, &["name", "displayName"]);
                let addr = first_str(it, &["email", "emailAddress", "address"]);
                match name_addr(&name, &addr) {
                    Some(n) => names.push(n),
                    None => {
                        return Err(resp_err(
                            OP,
                            "malformed_sender",
                            format!("senders[{i}] 缺少姓名或邮箱"),
                        ))
                    }
                }
            }
            Ok(json!(names))
        }
        Some(Value::Array(_)) | None => mail_from(t),
        Some(_) => Err(resp_err(OP, "malformed_sender", "senders 应为数组")),
    }
}

/// 读回邮件里的地址列表，规范化（小写、去重、排序）。
fn read_addresses(m: &Value, op: &str, field: &str) -> DtResult<Vec<String>> {
    let Some(raw) = m.get(field) else {
        return Err(resp_err(
            op,
            "missing_verification_field",
            format!("读回邮件缺少 {field}"),
        ));
    };
    let Some(items) = raw.as_array() else {
        return Err(resp_err(
            op,
            "malformed_verification_field",
            format!("读回邮件 {field} 应为数组"),
        ));
    };
    let mut out = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let addr = match it {
            Value::String(s) => s.clone(),
            Value::Object(_) => first_str(it, &["email", "address"]),
            _ => {
                return Err(resp_err(
                    op,
                    "malformed_verification_field",
                    format!("读回邮件 {field}[{i}] 类型无效"),
                ))
            }
        };
        if addr.trim().is_empty() {
            return Err(resp_err(
                op,
                "malformed_verification_field",
                format!("读回邮件 {field}[{i}] 缺少邮箱地址"),
            ));
        }
        out.push(addr);
    }
    Ok(normalized(&out))
}

fn normalized(v: &[String]) -> Vec<String> {
    v.iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn verify_addresses(m: &Value, op: &str, field: &str, requested: &[String]) -> DtResult<()> {
    if read_addresses(m, op, field)? != normalized(requested) {
        return Err(resp_err(
            op,
            "verification_mismatch",
            format!("读回邮件 {field} 与请求不一致"),
        ));
    }
    Ok(())
}

fn verify_sender(m: &Value, op: &str, requested: &str) -> DtResult<()> {
    let actual = match m.get("from") {
        None => {
            return Err(resp_err(
                op,
                "missing_verification_field",
                "读回邮件缺少 from",
            ))
        }
        Some(Value::String(s)) => s.clone(),
        Some(v @ Value::Object(_)) => first_str(v, &["email", "address"]),
        Some(_) => {
            return Err(resp_err(
                op,
                "malformed_verification_field",
                "读回邮件 from 类型无效",
            ))
        }
    };
    if !actual.trim().eq_ignore_ascii_case(requested.trim()) {
        return Err(resp_err(
            op,
            "verification_mismatch",
            "读回邮件发件地址与请求不一致",
        ));
    }
    Ok(())
}

fn template_subject(t: &Value) -> String {
    t.get("message")
        .map(|m| first_str(m, &["subject"]))
        .unwrap_or_default()
}

fn template_body(t: &Value) -> String {
    t.get("message")
        .map(|m| first_str(m, &["markdownBody", "body"]))
        .unwrap_or_default()
}

/// RFC3339 且必须是 UTC。
fn check_utc(v: &str, name: &str) -> DtResult<chrono::DateTime<chrono::FixedOffset>> {
    let t = chrono::DateTime::parse_from_rfc3339(v.trim())
        .map_err(|_| DtError::validation(format!("{name} 必须是 RFC3339 时间")))?;
    if t.offset().local_minus_utc() != 0 {
        return Err(DtError::validation(format!("{name} 必须使用 UTC 时区")));
    }
    Ok(t)
}

/* ---------------- 收信规则条件校验（dws validateMailRuleConditions） ---------------- */

fn rule_ops(object: &str) -> Option<&'static [&'static str]> {
    Some(match object {
        "from" | "to" => &["include", "exclude", "oneof", "noneof"],
        "subject" => &["include", "exclude"],
        "attachment" => &["exist"],
        "x-aliyun-size" => &["greater", "less"],
        _ => return None,
    })
}

fn validate_rule_conditions(v: &Value) -> DtResult<()> {
    let Some(conds) = v.as_array() else {
        return Err(DtError::validation("conditions 必须是 JSON 数组"));
    };
    for (i, c) in conds.iter().enumerate() {
        if !c.is_object() {
            return Err(DtError::validation(format!("conditions[{i}] 必须是对象")));
        }
        let object = c
            .get("object")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let Some(allowed) = rule_ops(object) else {
            return Err(DtError::validation(format!(
                "conditions[{i}].object 不支持 {object:?}；支持: from/to/subject/attachment/x-aliyun-size"
            )));
        };
        let Some(ors) = c.get("or").and_then(Value::as_array) else {
            return Err(DtError::validation(format!(
                "conditions[{i}].or 必须是数组"
            )));
        };
        for (j, o) in ors.iter().enumerate() {
            if !o.is_object() {
                return Err(DtError::validation(format!(
                    "conditions[{i}].or[{j}] 必须是对象"
                )));
            }
            let Some(ands) = o.get("and").and_then(Value::as_array) else {
                return Err(DtError::validation(format!(
                    "conditions[{i}].or[{j}].and 必须是数组"
                )));
            };
            for (k, e) in ands.iter().enumerate() {
                if !e.is_object() {
                    return Err(DtError::validation(format!(
                        "conditions[{i}].or[{j}].and[{k}] 必须是对象"
                    )));
                }
                let op = e
                    .get("operation")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                if !allowed.contains(&op) {
                    return Err(DtError::validation(format!(
                        "conditions[{i}].or[{j}].and[{k}].operation={op:?} 与 object={object:?} 不匹配"
                    )));
                }
            }
        }
    }
    Ok(())
}

/* ---------------- 附件（dws runMailDraftWithAttachment） ---------------- */

/// 预校验后的本地附件。
#[derive(Debug, Clone)]
struct Attach {
    path: PathBuf,
    name: String,
    size: u64,
    /// 内联附件的 contentId
    cid: Option<String>,
}

const INLINE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg"];

/// dws `generateContentId`：`inline-{小写文件名去扩展名，空格换 -}-{序号}@alimail.com`。
fn content_id(name: &str, index: usize) -> String {
    let stem = Path::new(name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    format!(
        "inline-{}-{index}@alimail.com",
        stem.replace(' ', "-").to_lowercase()
    )
}

fn inline_tag(cid: &str, name: &str) -> String {
    format!(r#"<img src="cid:{cid}" alt="{name}">"#)
}

/// dws `injectInlineCids`：替换 `[inline:文件名]`，换行转 `<br>`，未引用的追加到末尾，包成 HTML。
fn inject_inline_cids(body: &str, inline: &[Attach]) -> String {
    let mut html = body.replace('\n', "<br>");
    for f in inline {
        let cid = f.cid.as_deref().unwrap_or_default();
        html = html.replace(&format!("[inline:{}]", f.name), &inline_tag(cid, &f.name));
    }
    for f in inline {
        if !body.contains(&format!("[inline:{}]", f.name)) {
            html.push_str("<br>");
            html.push_str(&inline_tag(f.cid.as_deref().unwrap_or_default(), &f.name));
        }
    }
    format!("<html><body>{html}</body></html>")
}

/// dws `parseMailAccountType`：在 list_user_mailboxes 结果里找该邮箱的 type，默认 ENTERPRISE。
fn account_type(data: &Value, email: &str) -> String {
    let d = data.get("result").filter(|r| r.is_object()).unwrap_or(data);
    d.get("emailAccounts")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter().find_map(|acc| {
                let e = acc.get("email").and_then(Value::as_str)?;
                if e.to_lowercase() == email.to_lowercase() {
                    acc.get("type").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                }
            })
        })
        .unwrap_or_else(|| "ENTERPRISE".into())
}

/// dws `mailUploadBaseURL`。
fn mail_base_url(account: &str) -> &'static str {
    if account.eq_ignore_ascii_case("PERSONAL") {
        "https://alimail-personal.aliyuncs.com"
    } else {
        "https://alimail-cn.aliyuncs.com"
    }
}

fn full_url(account: &str, raw: &str) -> String {
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("{}{raw}", mail_base_url(account))
    }
}

fn unwrap_result(v: &Value) -> &Value {
    v.get("result").filter(|r| r.is_object()).unwrap_or(v)
}

/// dws `parseMailDraftId`：`result.message.id` 或 `result.messageId`。
fn parse_draft_id(v: &Value) -> DtResult<String> {
    let d = unwrap_result(v);
    let id = d
        .get("message")
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            d.get("messageId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        });
    id.map(str::to_string)
        .ok_or_else(|| DtError::api(format!("create_draft 响应缺少 messageId: {v}")))
}

fn session_url(v: &Value, key: &str, tool: &str) -> DtResult<String> {
    unwrap_result(v)
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| DtError::api(format!("{tool} 响应缺少 {key}: {v}")))
}

/// dws `httpPutMailAttachment`：POST 文件内容（application/octet-stream），要求 HTTP 200。
async fn post_attachment(url: &str, f: &Attach) -> DtResult<()> {
    let file = tokio::fs::File::open(&f.path)
        .await
        .map_err(|e| DtError::validation(format!("打开文件失败: {e}")))?;
    let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
    let resp = crate::dingtalk::files::transfer_http()?
        .post(url)
        .timeout(MAIL_HTTP_TIMEOUT)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Length", f.size.to_string())
        .body(body)
        .send()
        .await?;
    let status = resp.status().as_u16();
    if status != 200 {
        let t: String = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect();
        return Err(DtError::api(format!("附件上传失败: HTTP {status}: {t}")).with_status(status));
    }
    Ok(())
}

/// dws `sanitizeMailFilename`；另外把 Windows 不允许的文件名字符换成 `_`。
fn sanitize_filename(name: &str) -> String {
    let n: String = name
        .trim()
        .chars()
        .filter(|c| *c != '\0')
        .map(|c| {
            if c == '/' || c == '\\' || c < ' ' || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if n.is_empty() {
        "mail".into()
    } else {
        n
    }
}

/// 写临时文件再提交：overwrite=false 时目标已存在即失败（dws `atomicWriteFile`）。
fn write_atomic(dest: &Path, data: &[u8], overwrite: bool) -> DtResult<()> {
    let dir = dest.parent().unwrap_or_else(|| Path::new("."));
    let base = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{base}.{}.tmp", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, data)
        .map_err(|e| DtError::validation(format!("写入临时文件失败: {e}")))?;
    let r = if overwrite {
        rename_retry(&tmp, dest).map_err(|e| DtError::validation(format!("重命名文件失败: {e}")))
    } else {
        match std::fs::hard_link(&tmp, dest) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(DtError::validation(
                format!("文件 {} 已存在，设置 overwrite 覆盖", dest.display()),
            )),
            Err(_) if !dest.exists() => std::fs::rename(&tmp, dest)
                .map_err(|e| DtError::validation(format!("保存文件失败: {e}"))),
            Err(e) => Err(DtError::validation(format!("保存文件失败: {e}"))),
        }
    };
    let _ = std::fs::remove_file(&tmp);
    r
}

/// Windows 上覆盖刚写过的文件时，杀毒/索引服务可能短暂占用目标，rename 返回拒绝访问；重试几次。
fn rename_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            r => return r,
        }
    }
}

/* ---------------- 批量查员工（dws mail_user_batch.go） ---------------- */

#[derive(Debug, Default)]
struct BatchItem {
    id: String,
    email: String,
    user: Option<Value>,
    not_found: bool,
    failure: Option<Value>,
}

/// 后端因单个非法邮箱拒绝整批（仅此错误允许逐项兜底）。
fn rejected_address(e: &DtError) -> bool {
    matches!(e.kind, ErrorKind::Api | ErrorKind::Business)
        && matches!(e.code.as_deref(), Some("1001") | Some("SYSTEM_ERROR"))
        && e.message.contains("orgEmails[")
        && e.message.contains("必须是完整有效的企业邮箱地址")
}

/// 鉴权 / 权限 / 网络类全局故障：不降级成单项失败。
fn global_failure(e: &DtError) -> bool {
    e.is_auth()
        || e.kind == ErrorKind::Network
        || e.http_status == Some(403)
        || e.code
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("noPermission"))
}

fn batch_result(items: &[BatchItem], cause: Option<DtError>) -> ApiResult {
    const TOOL: &str = "batch_get_users_by_org_emails";
    let (mut users, mut missing, mut succeeded, mut failed, mut unknown) =
        (vec![], vec![], vec![], vec![], vec![]);
    for it in items {
        if let Some(f) = &it.failure {
            failed.push(json!({ "id": it.id, "error": f }));
        } else if it.user.is_some() || it.not_found {
            let mut e = json!({ "id": it.id, "orgEmail": it.email, "found": it.user.is_some() });
            match &it.user {
                Some(u) => {
                    users.push(u.clone());
                    e["user"] = u.clone();
                }
                None => missing.push(json!(it.email)),
            }
            succeeded.push(e);
        } else {
            unknown.push(json!({ "id": it.id, "reason": "lookup did not return a valid employee or confirm not-found; retry this address" }));
        }
    }
    if let Some(e) = cause {
        let mut r = fail(TOOL, e);
        r.data = Some(
            json!({ "partialResult": { "total": items.len(), "succeeded": succeeded, "failed": failed, "unknown": unknown } }),
        );
        return r;
    }
    if failed.is_empty() && unknown.is_empty() {
        return done(
            TOOL,
            json!({ "success": true, "result": { "users": users, "notFoundOrgEmails": missing } }),
        );
    }
    let mut r = if succeeded.is_empty() {
        fail(TOOL, DtError::api("no email lookup has a confirmed result"))
    } else {
        fail(
            TOOL,
            DtError::api("部分邮箱查询失败（partial_failure），见 data.failed / data.unknown"),
        )
    };
    r.data = Some(if succeeded.is_empty() {
        json!({ "failed": failed, "unknown": unknown })
    } else {
        json!({ "total": items.len(), "succeeded": succeeded, "failed": failed, "unknown": unknown })
    });
    r
}

/// 单个员工结果的字段类型（dws `callMailUserLookupResult` 的结构体解码）。
fn check_employee(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(o) => {
            let int_ok = |k: &str| o.get(k).is_none_or(|x| x.is_null() || x.as_i64().is_some());
            let str_ok = |k: &str| o.get(k).is_none_or(|x| x.is_null() || x.is_string());
            int_ok("uid")
                && int_ok("orgId")
                && str_ok("staffId")
                && str_ok("name")
                && str_ok("orgEmail")
        }
        _ => false,
    }
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl DingTalkBot {
    async fn mail_call(&self, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(P, tool, args).await
    }

    async fn mail_read(&self, tool: &str, args: DtResult<Value>) -> ApiResult {
        match args {
            Ok(a) => self.read(P, tool, a).await,
            Err(e) => fail(tool, e),
        }
    }

    async fn mail_write(&self, label: &str, tool: &str, args: DtResult<Value>) -> ApiResult {
        let to = args
            .as_ref()
            .ok()
            .and_then(|a| a.get("email").or_else(|| a.get("from")).cloned())
            .unwrap_or(Value::Null);
        self.write(
            WriteMeta::new(label).to(json!({ "email": to })),
            P,
            tool,
            args,
        )
        .await
    }

    /// `email` 为空时取当前身份的第一个邮箱（dws `mailResolveMailbox` / `searchMailFirstMailbox`）。
    async fn mail_resolve_mailbox(&self, email: Option<&str>) -> DtResult<String> {
        if let Some(e) = email.map(str::trim).filter(|e| !e.is_empty()) {
            return Ok(e.to_string());
        }
        let data = self.mail_call("list_user_mailboxes", json!({})).await?;
        mailbox_addresses(&data)?
            .into_iter()
            .next()
            .ok_or_else(|| DtError::validation("当前身份没有可用邮箱，请用 email 指定"))
    }

    /// dws `recentMailInboxFolder`：在顶层文件夹里按名称（收件箱 / Inbox）找收件箱 ID。
    async fn mail_inbox_folder(&self, email: &str) -> DtResult<String> {
        let data = self
            .mail_call("list_folders", json!({ "email": email }))
            .await?;
        let folders = rows_with_id(&data, "mail/list_folders", "folders", &["id"])?;
        for f in &folders {
            let name = first_str(f, &["displayName", "name", "folderName"]).to_lowercase();
            if name == "收件箱" || name == "inbox" {
                let id = first_str(f, &["id", "folderId"]);
                if !id.is_empty() {
                    return Ok(id);
                }
            }
        }
        Err(DtError::validation(
            "未找到收件箱文件夹，请用 folder 指定文件夹 ID（可通过 mail_folder_list 获取）",
        ))
    }

    /// dws `mailReadMessage`：读取并校验返回的邮件 ID 与请求一致。
    async fn mail_read_message(&self, email: &str, id: &str) -> DtResult<Value> {
        const OP: &str = "mail/get_email_by_message_id";
        let data = self
            .mail_call(
                "get_email_by_message_id",
                json!({ "email": email, "messageId": id }),
            )
            .await?;
        let m = require_object(&data, OP, "message")?;
        require_identity(&m, OP, id, &["id"])?;
        Ok(m)
    }

    /// dws `mailReadTemplate`。
    async fn mail_read_template(&self, email: &str, id: &str) -> DtResult<Value> {
        const OP: &str = "mail/get_user_message_template";
        let data = self
            .mail_call(
                "get_user_message_template",
                json!({ "email": email, "id": id }),
            )
            .await?;
        require_success(&data, OP)?;
        let t: Map<String, Value> = data
            .as_object()
            .map(|o| {
                o.iter()
                    .filter(|(k, _)| {
                        !["success", "errorCode", "errorMsg", "arguments"].contains(&k.as_str())
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if t.is_empty() {
            return Err(resp_err(OP, "missing_result", "模板详情为空"));
        }
        let t = Value::Object(t);
        require_identity(&t, OP, id, &["id"])?;
        Ok(t)
    }

    /* ================================================================ */
    /* 邮箱                                                             */
    /* ================================================================ */

    /// 当前用户的邮箱地址（dws `mail mailbox list` → `mail/list_user_mailboxes`）。只读。
    pub async fn mail_mailbox_list(&self) -> ApiResult {
        self.read(P, "list_user_mailboxes", json!({})).await
    }

    /// 邮箱详细信息：容量、别名等（dws `mail mailbox profile` → `mail/get_mailbox_profile`）。只读。
    pub async fn mail_mailbox_profile(&self, email: &str) -> ApiResult {
        let args = required(email, "email").map(|e| json!({ "email": e }));
        self.mail_read("get_mailbox_profile", args).await
    }

    /// 共享给我的邮箱（dws `mail mailbox shared-with-me` → `mail/list_shared_with_me`）。只读。
    pub async fn mail_shared_with_me(&self, limit: Option<i64>, offset: Option<i64>) -> ApiResult {
        let mut a = Map::new();
        if let Some(l) = limit {
            a.insert("limit".into(), json!(l));
        }
        if let Some(o) = offset {
            a.insert("offset".into(), json!(o));
        }
        self.read(P, "list_shared_with_me", Value::Object(a)).await
    }

    /* ================================================================ */
    /* 邮件：读                                                         */
    /* ================================================================ */

    /// KQL 搜索邮件，只返回 ID 与元信息（dws `mail message search` → `mail/search_emails`）。只读。
    /// `limit` 默认 20（按 dws 以字符串传 `size`）。
    pub async fn mail_message_search(
        &self,
        email: &str,
        query: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "email": required(email, "email")?,
                "query": required(query, "query")?,
                "size": limit.unwrap_or(20).to_string(),
            });
            if let Some(c) = cursor.filter(|c| !c.is_empty()) {
                a["cursor"] = json!(c);
            }
            Ok(a)
        })();
        self.mail_read("search_emails", args).await
    }

    /// 列出文件夹里的邮件（dws `mail message list`：拼 `folderId:<id>` 调 `mail/search_emails`）。只读。
    /// `folder_id` 默认 `2`（收件箱）；1=已发送 3=垃圾邮件 5=草稿 6=已删除。
    pub async fn mail_message_list(
        &self,
        email: &str,
        folder_id: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let folder = folder_id
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .unwrap_or("2");
        self.mail_message_search(email, &format!("folderId:{folder}"), limit, cursor)
            .await
    }

    /// 读一封邮件的完整正文（dws `mail +message` / `mail message get` → `mail/get_email_by_message_id`）。只读。
    /// `email` 省略时取当前身份的第一个邮箱；要求返回的邮件 ID 与请求一致，`data = { value }`。
    pub async fn mail_message(&self, id: &str, email: Option<&str>) -> ApiResult {
        const TOOL: &str = "get_email_by_message_id";
        let r = async {
            let id = required(id, "id")?;
            let email = self.mail_resolve_mailbox(email).await?;
            self.mail_read_message(&email, &id).await
        }
        .await;
        match r {
            Ok(m) => done(TOOL, json!({ "value": m })),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 按顺序读多封邮件并逐封校验身份（dws `mail +messages`）。只读。`ids` 1-100 个。
    pub async fn mail_messages(&self, ids: impl StrList, email: Option<&str>) -> ApiResult {
        const TOOL: &str = "get_email_by_message_id";
        let ids = ids.into_vec();
        let r = async {
            if ids.is_empty() || ids.len() > 100 {
                return Err(DtError::validation("ids 需要 1 到 100 个邮件 ID"));
            }
            if let Some(i) = ids.iter().position(|s| s.trim().is_empty()) {
                return Err(DtError::validation(format!("ids 第 {i} 项为空")));
            }
            let email = self.mail_resolve_mailbox(email).await?;
            // 只读、互不依赖：有界并发，按原顺序收集；遇到第一封失败即返回（与串行时同一个错误）
            let mut stream = futures_util::stream::iter(
                ids.iter().map(|id| self.mail_read_message(&email, id.trim())),
            )
            .buffered(MAIL_READ_CONCURRENCY);
            let mut out = Vec::with_capacity(ids.len());
            while let Some(m) = stream.next().await {
                out.push(m?);
            }
            Ok(json!({ "count": out.len(), "messages": out }))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 批量获取邮件详情，最多 20 个（dws `mail message batch-get`，循环 `get_email_by_message_id`）。只读。
    /// `data = { email, messages: [{ id, result }] }`；任一封失败则整体失败。
    pub async fn mail_batch_get(&self, email: &str, ids: impl StrList) -> ApiResult {
        const TOOL: &str = "get_email_by_message_id";
        let ids = recipients(&ids.into_vec());
        let r = async {
            let email = required(email, "email")?;
            if ids.is_empty() {
                return Err(DtError::validation("ids 至少需要 1 个邮件 ID"));
            }
            if ids.len() > 20 {
                return Err(DtError::validation(format!(
                    "ids 单次最多支持 20 个邮件 ID，当前: {}",
                    ids.len()
                )));
            }
            let em = email.as_str();
            let mut stream = futures_util::stream::iter(ids.iter().map(|id| async move {
                self.mail_call(TOOL, json!({ "email": em, "messageId": id }))
                    .await
                    .map(|d| json!({ "id": id, "result": d }))
                    .map_err(|e| ctx(&format!("获取邮件详情失败 id={id}"), e))
            }))
            .buffered(MAIL_READ_CONCURRENCY);
            let mut items = Vec::with_capacity(ids.len());
            while let Some(it) = stream.next().await {
                items.push(it?);
            }
            Ok(json!({ "email": email, "messages": items }))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 按 internetMessageId 查邮件发送状态（dws `mail message verify` → `mail/get_email_by_internet_message_id`）。只读。
    pub async fn mail_verify(&self, email: &str, internet_message_id: &str) -> ApiResult {
        let args = (|| {
            Ok(json!({
                "email": required(email, "email")?,
                "internetMessageId": required(internet_message_id, "internet_message_id")?,
            }))
        })();
        self.mail_read("get_email_by_internet_message_id", args)
            .await
    }

    /// 导出邮件为 EML 文件（dws `mail message export`：`get_email_by_message_id` → `export_message_mime` → 写本地）。
    /// `filename` 不含扩展名，省略用邮件主题；文件写在 `options().cwd` 下。dry_run 时不调用、不写文件。
    pub async fn mail_export(
        &self,
        email: &str,
        id: &str,
        filename: Option<&str>,
        overwrite: bool,
    ) -> ApiResult {
        const TOOL: &str = "export_message_mime";
        let r = async {
            let email = required(email, "email")?;
            let id = required(id, "id")?;
            if self.options().dry_run {
                return Ok(None);
            }
            let mut name = filename
                .map(str::to_string)
                .filter(|f| !f.is_empty())
                .unwrap_or_default();
            if name.is_empty() {
                let m = self
                    .mail_call(
                        "get_email_by_message_id",
                        json!({ "email": email, "messageId": id }),
                    )
                    .await
                    .map_err(|e| ctx("获取邮件信息失败", e))?;
                let d = unwrap_result(&m);
                let d = d.get("message").filter(|x| x.is_object()).unwrap_or(d);
                name = d
                    .get("subject")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if name.is_empty() {
                    name = id.clone();
                }
            }
            let name = sanitize_filename(&name);
            let x = self
                .mail_call(TOOL, json!({ "email": email, "id": id }))
                .await
                .map_err(|e| ctx("导出邮件失败", e))?;
            let eml = unwrap_result(&x)
                .get("emlContent")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| DtError::api(format!("导出结果为空: {x}")))?
                .to_string();
            let cwd = self.options().cwd.clone();
            let dest = files::resolve_output_path(&cwd, &format!("{name}.eml"), "", overwrite, "")?;
            // 写文件和 Windows 上的 rename 重试（含短暂 sleep）放到阻塞线程池
            {
                let (dest, bytes) = (dest.clone(), eml.as_bytes().to_vec());
                tokio::task::spawn_blocking(move || write_atomic(&dest, &bytes, overwrite))
                    .await
                    .map_err(|e| DtError::api(format!("写入文件时出错: {e}")))??;
            }
            Ok(Some(
                json!({ "path": files::rel_path(&cwd, &dest), "bytes": eml.len() }),
            ))
        }
        .await;
        match r {
            Ok(Some(d)) => done(TOOL, d),
            Ok(None) => ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(tool_name(TOOL)),
                arguments: Some(
                    json!({ "email": email, "messageId": id, "filename": filename, "overwrite": overwrite,
                    "plan": "get_email_by_message_id → export_message_mime → 写入本地 .eml 文件" }),
                ),
                ..Default::default()
            },
            Err(e) => fail(TOOL, e),
        }
    }

    /* ================================================================ */
    /* 邮件：发送 / 回复 / 转发（含附件）                                */
    /* ================================================================ */

    /// 在工作目录内预校验附件：存在、不是目录、非空；内联附件必须是图片并生成 contentId。
    fn mail_prepare_attachments(
        &self,
        attachments: &[String],
        inline: &[String],
    ) -> DtResult<(Vec<Attach>, Vec<Attach>)> {
        let cwd = &self.options().cwd;
        let check = |raw: &str, kind: &str| -> DtResult<(PathBuf, String, u64)> {
            let p = files::safe_input_path(cwd, raw)?;
            let md = std::fs::metadata(&p)
                .map_err(|e| DtError::validation(format!("无法读取{kind} {raw}: {e}")))?;
            if md.is_dir() {
                return Err(DtError::validation(format!("{raw} 是目录，不是文件")));
            }
            if md.len() == 0 {
                return Err(DtError::validation(format!("{kind} {raw} 是空文件")));
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            Ok((p, name, md.len()))
        };
        let mut a = Vec::new();
        for raw in attachments {
            let (path, name, size) = check(raw, "附件")?;
            a.push(Attach {
                path,
                name,
                size,
                cid: None,
            });
        }
        let mut b = Vec::new();
        for (i, raw) in inline.iter().enumerate() {
            let (path, name, size) = check(raw, "内联附件")?;
            let ext = Path::new(&name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !INLINE_EXTS.contains(&ext.as_str()) {
                return Err(DtError::validation(format!(
                    "不支持将 {name:?} 作为内联附件（扩展名 .{ext} 不是图片类型）；支持 jpg/jpeg/png/gif/webp/bmp/svg，其他文件请放进 attachments"
                )));
            }
            let cid = content_id(&name, i + 1);
            b.push(Attach {
                path,
                name,
                size,
                cid: Some(cid),
            });
        }
        Ok((a, b))
    }

    /// dws `runMailDraftWithAttachment`：查邮箱类型 → 建 / 改草稿 → 逐个建上传会话并上传，返回 messageId。
    async fn mail_draft_with_attachments(
        &self,
        draft_tool: &str,
        mut args: Map<String, Value>,
        message_id: Option<String>,
        body: &str,
        files: &[Attach],
        inline: &[Attach],
    ) -> DtResult<String> {
        let from = args
            .get("from")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let boxes = self
            .mail_call("list_user_mailboxes", json!({}))
            .await
            .map_err(|e| ctx("查询邮箱列表失败", e))?;
        let account = account_type(&boxes, &from);
        if !inline.is_empty() {
            args.insert("body".into(), json!(inject_inline_cids(body, inline)));
        }
        let id = match message_id {
            None => {
                let d = self
                    .mail_call(draft_tool, Value::Object(args))
                    .await
                    .map_err(|e| ctx("创建草稿失败", e))?;
                parse_draft_id(&d)?
            }
            Some(id) => {
                self.mail_call("update_draft", Value::Object(args))
                    .await
                    .map_err(|e| ctx("更新草稿失败", e))?;
                id
            }
        };
        for f in files.iter().chain(inline) {
            let kind = if f.cid.is_some() {
                "内联附件"
            } else {
                "附件"
            };
            let mut s = json!({ "email": from, "messageId": id, "name": f.name, "isInline": f.cid.is_some() });
            if let Some(c) = &f.cid {
                s["contentId"] = json!(c);
            }
            let sess = self
                .mail_call("create_upload_session", s)
                .await
                .map_err(|e| ctx(&format!("创建{kind} {} 上传会话失败", f.name), e))?;
            let url = session_url(&sess, "uploadUrl", "create_upload_session")
                .map_err(|e| ctx(&format!("解析{kind} {} 上传信息失败", f.name), e))?;
            post_attachment(&full_url(&account, &url), f)
                .await
                .map_err(|e| ctx(&format!("上传{kind} {} 失败", f.name), e))?;
        }
        Ok(id)
    }

    /// 草稿编排 + 最终一步写调用（`final_tool` 的参数由编排结果生成）。dry_run 时只做本地校验。
    #[allow(clippy::too_many_arguments)]
    async fn mail_compose(
        &self,
        label: &str,
        draft_tool: &str,
        args: DtResult<Map<String, Value>>,
        message_id: Option<String>,
        attachments: &[String],
        inline: &[String],
        final_tool: &str,
        final_args: impl FnOnce(&str, String) -> Value,
    ) -> ApiResult {
        let prepared =
            args.and_then(|a| Ok((a, self.mail_prepare_attachments(attachments, inline)?)));
        let from = prepared
            .as_ref()
            .ok()
            .and_then(|(a, _)| a.get("from").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        let meta = WriteMeta::new(label).to(json!({ "email": from }));
        let (a, (fa, ia)) = match prepared {
            Ok(x) => x,
            Err(e) => return self.write(meta, P, final_tool, Err(e)).await,
        };
        if self.options().dry_run {
            let plan = json!({
                "draftTool": if message_id.is_some() { "update_draft" } else { draft_tool },
                "draft": a,
                "attachments": fa.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
                "inlineAttachments": ia.iter().map(|f| json!({ "name": f.name, "contentId": f.cid })).collect::<Vec<_>>(),
                "then": final_tool,
            });
            return self.write(meta, P, final_tool, Ok(plan)).await;
        }
        let body = a
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let r = self
            .mail_draft_with_attachments(draft_tool, a, message_id, &body, &fa, &ia)
            .await
            .map(|id| final_args(&from, id));
        self.write(meta, P, final_tool, r).await
    }

    /// 发邮件（dws `mail message send`）。无附件时调 `mail/send_email`；有 `attachments` / `inline_attachments` 时
    /// 建草稿 → 上传附件 → `mail/send_draft`（saveToSentItems=true）。
    pub async fn mail_send(&self, o: MailSendOptions) -> ApiResult {
        let args = (|| {
            let to = recipients(&o.to);
            if to.is_empty() {
                return Err(DtError::validation("to 不能为空"));
            }
            let mut a = Map::new();
            a.insert("from".into(), json!(required(&o.from, "from")?));
            a.insert("toRecipients".into(), json!(to));
            a.insert("subject".into(), json!(required(&o.subject, "subject")?));
            a.insert("body".into(), json!(required(&o.content, "content")?));
            let cc = recipients(&o.cc);
            if !cc.is_empty() {
                a.insert("ccRecipients".into(), json!(cc));
            }
            Ok(a)
        })();
        if o.attachments.is_empty() && o.inline_attachments.is_empty() {
            return self
                .mail_write("mailSend", "send_email", args.map(Value::Object))
                .await;
        }
        self.mail_compose(
            "mailSend",
            "create_draft",
            args,
            None,
            &o.attachments,
            &o.inline_attachments,
            "send_draft",
            |from, id| json!({ "email": from, "messageId": id, "saveToSentItems": true }),
        )
        .await
    }

    /// 回复邮件（dws `mail message reply`：`create_reply_draft` → 上传附件 → `send_draft`）。
    /// 按 dws，`to` 以逗号拼接的字符串放在 `to` 字段。
    pub async fn mail_reply(&self, o: MailReplyOptions) -> ApiResult {
        self.mail_reply_like("mailReply", "create_reply_draft", o, false)
            .await
    }

    /// 回复所有人（dws `mail message reply-all`：`create_replyall_draft` → 上传附件 → `send_draft`）。
    pub async fn mail_reply_all(&self, o: MailReplyOptions) -> ApiResult {
        self.mail_reply_like("mailReplyAll", "create_replyall_draft", o, true)
            .await
    }

    /// 转发邮件（dws `mail message forward`：`create_forward_draft` → 上传附件 → `send_draft`）。
    pub async fn mail_forward(&self, o: MailReplyOptions) -> ApiResult {
        self.mail_reply_like("mailForward", "create_forward_draft", o, true)
            .await
    }

    async fn mail_reply_like(
        &self,
        label: &str,
        draft_tool: &str,
        o: MailReplyOptions,
        list_to: bool,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Map::new();
            a.insert("from".into(), json!(required(&o.from, "from")?));
            a.insert("messageId".into(), json!(required(&o.id, "id")?));
            let to = recipients(&o.to);
            if !to.is_empty() {
                if list_to {
                    a.insert("toRecipients".into(), json!(to));
                } else {
                    a.insert("to".into(), json!(to.join(",")));
                }
            }
            if let Some(s) = o.subject.as_deref().filter(|s| !s.is_empty()) {
                a.insert("subject".into(), json!(s));
            }
            if let Some(b) = o.content.as_deref().filter(|s| !s.is_empty()) {
                a.insert("body".into(), json!(b));
            }
            Ok(a)
        })();
        self.mail_compose(
            label,
            draft_tool,
            args,
            None,
            &o.attachments,
            &o.inline_attachments,
            "send_draft",
            |from, id| json!({ "email": from, "messageId": id, "saveToSentItems": true }),
        )
        .await
    }

    /* ================================================================ */
    /* 邮件：整理                                                       */
    /* ================================================================ */

    /// 批量移动邮件（dws `mail message batch-move` → `mail/batch_move_message`）。
    pub async fn mail_batch_move(&self, email: &str, ids: impl StrList, folder: &str) -> ApiResult {
        let ids = recipients(&ids.into_vec());
        let args = (|| {
            let email = required(email, "email")?;
            if ids.is_empty() {
                return Err(DtError::validation("ids 不能为空"));
            }
            Ok(
                json!({ "email": email, "ids": ids, "destinationFolderId": required(folder, "folder")? }),
            )
        })();
        self.mail_write("mailBatchMove", "batch_move_message", args)
            .await
    }

    /// 批量删除邮件（dws `mail message batch-delete` → `mail/batch_delete_message`）。
    pub async fn mail_batch_delete(&self, email: &str, ids: impl StrList) -> ApiResult {
        let ids = recipients(&ids.into_vec());
        let args = (|| {
            let email = required(email, "email")?;
            if ids.is_empty() {
                return Err(DtError::validation("ids 不能为空"));
            }
            Ok(json!({ "email": email, "ids": ids }))
        })();
        self.mail_write("mailBatchDelete", "batch_delete_message", args)
            .await
    }

    /// 批量改邮件状态（dws `mail message batch-update` → `mail/batch_update_message`）。
    /// `action`：markRead / markUnread / addTags / removeTags；后两者 `tags` 必填。
    pub async fn mail_batch_update(
        &self,
        email: &str,
        ids: impl StrList,
        action: &str,
        tags: impl StrList,
    ) -> ApiResult {
        let ids = recipients(&ids.into_vec());
        let tags = recipients(&tags.into_vec());
        let args = (|| {
            let email = required(email, "email")?;
            if ids.is_empty() {
                return Err(DtError::validation("ids 不能为空"));
            }
            let action = check_action(action, &tags, "tags")?;
            let mut a = json!({ "email": email, "ids": ids, "action": action });
            if !tags.is_empty() {
                a["tags"] = json!(tags);
            }
            Ok(a)
        })();
        self.mail_write("mailBatchUpdate", "batch_update_message", args)
            .await
    }

    /// 把邮件分享到 IM 聊天（dws `mail message share-to-chat` → `mail/share_message_to_chat`）。
    /// 服务端第一次返回 `sign`（风险确认）时自动带上 sign 再提交一次；`riskMessage` 放在 `data.riskMessage`。
    pub async fn mail_share_to_chat(
        &self,
        email: &str,
        id: &str,
        users: impl StrList,
    ) -> ApiResult {
        const TOOL: &str = "share_message_to_chat";
        let users = recipients(&users.into_vec());
        let args = (|| {
            let mut a = json!({ "email": required(email, "email")?, "id": required(id, "id")? });
            if !users.is_empty() {
                a["uids"] = json!(users);
            }
            Ok(a)
        })();
        let base = args.as_ref().ok().cloned();
        let r = self.mail_write("mailShareToChat", TOOL, args).await;
        if !r.ok || r.dry_run {
            return r;
        }
        let first = r.data.clone().unwrap_or(Value::Null);
        let first = unwrap_result(&first).clone();
        let sign = first
            .get("sign")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let (Some(sign), Some(mut a)) = (sign, base) else {
            return ApiResult {
                data: Some(first),
                ..r
            };
        };
        a["sign"] = json!(sign);
        let mut r2 = self.mail_write("mailShareToChat", TOOL, Ok(a)).await;
        if let Some(risk) = first
            .get("riskMessage")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(Value::Object(m)) = r2.data.as_mut() {
                m.insert("riskMessage".into(), json!(risk));
            }
        }
        r2
    }

    /// 撤回已发送的邮件（dws `mail sent-message recall` → `mail/recall_sent_message`）。
    pub async fn mail_recall(&self, email: &str, id: &str, subject: &str) -> ApiResult {
        let args = (|| {
            Ok(json!({
                "email": required(email, "email")?,
                "id": required(id, "id")?,
                "subject": required(subject, "subject")?,
            }))
        })();
        self.mail_write("mailRecall", "recall_sent_message", args)
            .await
    }

    /// 撤回进度（dws `mail sent-message recall-detail` → `mail/get_recall_detail`）。只读。`id` 是撤回任务 ID。
    pub async fn mail_recall_detail(&self, email: &str, id: &str) -> ApiResult {
        let args =
            (|| Ok(json!({ "email": required(email, "email")?, "id": required(id, "id")? })))();
        self.mail_read("get_recall_detail", args).await
    }

    /* ================================================================ */
    /* 草稿                                                             */
    /* ================================================================ */

    fn mail_draft_args(
        o: &MailDraftOptions,
        id: Option<&str>,
        need_subject: bool,
    ) -> DtResult<Map<String, Value>> {
        let mut a = Map::new();
        a.insert("from".into(), json!(required(&o.from, "from")?));
        if let Some(id) = id {
            a.insert("id".into(), json!(required(id, "id")?));
        }
        if need_subject {
            a.insert(
                "subject".into(),
                json!(required(
                    o.subject.as_deref().unwrap_or_default(),
                    "subject"
                )?),
            );
        }
        let to = recipients(&o.to);
        if !to.is_empty() {
            a.insert("toRecipients".into(), json!(to));
        }
        let cc = recipients(&o.cc);
        if !cc.is_empty() {
            a.insert("ccRecipients".into(), json!(cc));
        }
        if !need_subject {
            if let Some(s) = o.subject.as_deref().filter(|s| !s.is_empty()) {
                a.insert("subject".into(), json!(s));
            }
        }
        if let Some(b) = o.content.as_deref().filter(|s| !s.is_empty()) {
            a.insert("body".into(), json!(b));
        }
        Ok(a)
    }

    /// 创建草稿（dws `mail draft create` → `mail/create_draft`）。有附件时建草稿 → 上传附件 →
    /// 返回 `mail/get_email_by_message_id` 的草稿详情。
    pub async fn mail_draft_create(&self, o: MailDraftOptions) -> ApiResult {
        let args = Self::mail_draft_args(&o, None, true);
        if o.attachments.is_empty() && o.inline_attachments.is_empty() {
            return self
                .mail_write("mailDraftCreate", "create_draft", args.map(Value::Object))
                .await;
        }
        self.mail_compose(
            "mailDraftCreate",
            "create_draft",
            args,
            None,
            &o.attachments,
            &o.inline_attachments,
            "get_email_by_message_id",
            |from, id| json!({ "email": from, "messageId": id }),
        )
        .await
    }

    /// 更新草稿（dws `mail draft update` → `mail/update_draft`）。有附件时更新草稿 → 上传附件 →
    /// 返回 `mail/get_email_by_message_id` 的草稿详情。
    pub async fn mail_draft_update(&self, id: &str, o: MailDraftOptions) -> ApiResult {
        let args = Self::mail_draft_args(&o, Some(id), false);
        if o.attachments.is_empty() && o.inline_attachments.is_empty() {
            return self
                .mail_write("mailDraftUpdate", "update_draft", args.map(Value::Object))
                .await;
        }
        self.mail_compose(
            "mailDraftUpdate",
            "update_draft",
            args,
            Some(id.trim().to_string()),
            &o.attachments,
            &o.inline_attachments,
            "get_email_by_message_id",
            |from, id| json!({ "email": from, "messageId": id }),
        )
        .await
    }

    /// 发送草稿（dws `mail draft send` → `mail/send_draft`，saveToSentItems=true）。
    pub async fn mail_draft_send(&self, from: &str, id: &str) -> ApiResult {
        let args = (|| {
            Ok(
                json!({ "email": required(from, "from")?, "messageId": required(id, "id")?, "saveToSentItems": true }),
            )
        })();
        self.mail_write("mailDraftSend", "send_draft", args).await
    }

    /// 创建草稿并按 messageId 读回核对主题 / 正文 / 发件人 / 收件人（dws `mail +draft-create`）。
    /// 写入成功但核对失败时 `ok=false`，`data.receipt` 是写回执。
    pub async fn mail_draft_create_verified(&self, o: MailDraftCreateOptions) -> ApiResult {
        const OP: &str = "mail/create_draft";
        let to = recipients(&o.to);
        let cc = recipients(&o.cc);
        let args = (|| {
            let mut a = json!({ "from": required(&o.from, "from")?, "subject": o.subject });
            if !to.is_empty() {
                a["toRecipients"] = json!(to);
            }
            if !cc.is_empty() {
                a["ccRecipients"] = json!(cc);
            }
            if let Some(b) = &o.body {
                a["body"] = json!(b);
            }
            Ok(a)
        })();
        let r = self
            .mail_write("mailDraftCreate", "create_draft", args)
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let v = async {
            let written = r.data.clone().unwrap_or(Value::Null);
            let receipt = require_object(&written, OP, "result.message")
                .map_err(|e| resp_err(OP, "missing_write_receipt", e.message))?;
            require_identity(&receipt, OP, "", &["id"])?;
            let id = first_str(&receipt, &["id"]);
            let m = self.mail_read_message(o.from.trim(), &id).await?;
            if first_str(&m, &["subject"]) != o.subject {
                return Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "草稿读回主题与请求不一致",
                ));
            }
            if let Some(b) = &o.body {
                if first_str(&m, &["markdownBody", "body"]) != *b {
                    return Err(resp_err(
                        OP,
                        "verification_mismatch",
                        "草稿读回正文与请求不一致",
                    ));
                }
            }
            verify_sender(&m, OP, &o.from)?;
            if !o.to.is_empty() {
                verify_addresses(&m, OP, "toRecipients", &to)?;
            }
            if !o.cc.is_empty() {
                verify_addresses(&m, OP, "ccRecipients", &cc)?;
            }
            Ok(m)
        }
        .await;
        verified(r, v)
    }

    /// 修改草稿并按原 messageId 读回核对（dws `mail +draft-edit` → `mail/update_draft`）。
    /// `to` / `cc` / `subject` / `body` 至少一个是 Some。
    pub async fn mail_draft_edit(&self, o: MailDraftEditOptions) -> ApiResult {
        const OP: &str = "mail/update_draft";
        let to = o.to.as_deref().map(recipients);
        let cc = o.cc.as_deref().map(recipients);
        let args = (|| {
            if to.is_none() && cc.is_none() && o.subject.is_none() && o.body.is_none() {
                return Err(DtError::validation("至少指定 to、cc、subject、body 之一"));
            }
            let mut a = json!({ "from": required(&o.from, "from")?, "id": required(&o.id, "id")? });
            if let Some(t) = &to {
                a["toRecipients"] = json!(t);
            }
            if let Some(c) = &cc {
                a["ccRecipients"] = json!(c);
            }
            if let Some(s) = &o.subject {
                a["subject"] = json!(s);
            }
            if let Some(b) = &o.body {
                a["body"] = json!(b);
            }
            Ok(a)
        })();
        let r = self.mail_write("mailDraftEdit", "update_draft", args).await;
        if !r.ok || r.dry_run {
            return r;
        }
        let v = async {
            let written = r.data.clone().unwrap_or(Value::Null);
            let receipt = require_object(&written, OP, "result.message")
                .map_err(|e| resp_err(OP, "missing_write_receipt", e.message))?;
            require_identity(&receipt, OP, "", &["id"])?;
            if first_str(&receipt, &["id"]) != o.id.trim() {
                return Err(resp_err(
                    OP,
                    "identity_mismatch",
                    "更新回执的 messageId 与请求不一致",
                ));
            }
            let m = self.mail_read_message(o.from.trim(), o.id.trim()).await?;
            if o.subject
                .as_ref()
                .is_some_and(|s| first_str(&m, &["subject"]) != *s)
            {
                return Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "草稿读回主题与请求不一致",
                ));
            }
            if o.body
                .as_ref()
                .is_some_and(|b| first_str(&m, &["markdownBody", "body"]) != *b)
            {
                return Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "草稿读回正文与请求不一致",
                ));
            }
            verify_sender(&m, OP, &o.from)?;
            if let Some(t) = &to {
                verify_addresses(&m, OP, "toRecipients", t)?;
            }
            if let Some(c) = &cc {
                verify_addresses(&m, OP, "ccRecipients", c)?;
            }
            Ok(m)
        }
        .await;
        verified(r, v)
    }

    /* ================================================================ */
    /* 会话（thread）                                                   */
    /* ================================================================ */

    /// 列出文件夹下的邮件会话（dws `mail +thread-list` / `mail thread list` → `mail/list_mailbox_threads`）。只读。
    /// `data = { count, threads: [{conversationId, subject, lastUpdated, isRead}], complete, nextCursor?, raw }`。
    pub async fn mail_thread_list(&self, o: MailThreadListOptions) -> ApiResult {
        const TOOL: &str = "list_mailbox_threads";
        const OP: &str = "mail/list_mailbox_threads";
        let r = async {
            let email = required(&o.email, "email")?;
            let folder = required(&o.folder, "folder")?;
            let limit = check_size(o.limit.unwrap_or(20), "limit")?;
            let start = o
                .start
                .as_deref()
                .map(|s| check_utc(s, "start"))
                .transpose()?;
            let end = o.end.as_deref().map(|s| check_utc(s, "end")).transpose()?;
            if let (Some(s), Some(e)) = (start, end) {
                if e < s {
                    return Err(DtError::validation("end 不能早于 start"));
                }
            }
            let mut a = json!({ "email": email, "folderId": folder, "size": limit });
            if let Some(c) = &o.cursor {
                a["cursor"] = json!(c);
            }
            if let Some(s) = &o.start {
                a["startTime"] = json!(s);
            }
            if let Some(e) = &o.end {
                a["endTime"] = json!(e);
            }
            if let Some(asc) = o.ascending {
                a["isAscending"] = json!(asc);
            }
            let data = self.mail_call(TOOL, a).await?;
            let threads = project_collection(
                &data,
                OP,
                "result.conversations",
                &["id"],
                &[
                    ("conversationId", &["id"]),
                    ("subject", &["subject"]),
                    ("lastUpdated", &["lastModifiedDateTime"]),
                    ("isRead", &["isRead"]),
                ],
            )?;
            let (complete, next) = page(&data, OP, "result", o.cursor.as_deref())?;
            Ok(page_payload("threads", threads, complete, next, data))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 读完整会话并校验 conversationId（dws `mail +thread` / `mail thread get` → `mail/get_thread`）。只读。
    /// `email` 省略时取当前身份的第一个邮箱；`data = { value }`。
    pub async fn mail_thread(&self, id: &str, email: Option<&str>) -> ApiResult {
        const TOOL: &str = "get_thread";
        const OP: &str = "mail/get_thread";
        let r = async {
            let id = required(id, "id")?;
            let email = self.mail_resolve_mailbox(email).await?;
            let data = self
                .mail_call(TOOL, json!({ "email": email, "conversationId": id }))
                .await?;
            let c = require_object(&data, OP, "conversation")?;
            require_identity(&c, OP, &id, &["id"])?;
            Ok(json!({ "value": c }))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 修改单个会话（dws `mail thread update` → `mail/update_mailbox_thread`）。
    /// `action`：markRead / markUnread / addTags / removeTags；后两者 `tag_ids` 必填。
    pub async fn mail_thread_update(
        &self,
        email: &str,
        id: &str,
        action: &str,
        tag_ids: impl StrList,
    ) -> ApiResult {
        let tags = recipients(&tag_ids.into_vec());
        let args = (|| {
            let mut a = json!({
                "email": required(email, "email")?,
                "id": required(id, "id")?,
                "action": check_action(action, &tags, "tag_ids")?,
            });
            if !tags.is_empty() {
                a["tagIds"] = json!(tags);
            }
            Ok(a)
        })();
        self.mail_write("mailThreadUpdate", "update_mailbox_thread", args)
            .await
    }

    /// 批量修改会话，最多 100 个（dws `mail thread batch-update` → `mail/batch_update_mailbox_threads`）。
    pub async fn mail_thread_batch_update(
        &self,
        email: &str,
        ids: impl StrList,
        action: &str,
        tag_ids: impl StrList,
    ) -> ApiResult {
        let ids = recipients(&ids.into_vec());
        let tags = recipients(&tag_ids.into_vec());
        let args = (|| {
            let email = required(email, "email")?;
            if ids.is_empty() {
                return Err(DtError::validation("ids 不能为空"));
            }
            let action = check_action(action, &tags, "tag_ids")?;
            if ids.len() > 100 {
                return Err(DtError::validation(format!(
                    "ids 最多支持 100 个会话 ID，收到: {}",
                    ids.len()
                )));
            }
            let mut a = json!({ "email": email, "ids": ids, "action": action });
            if !tags.is_empty() {
                a["tagIds"] = json!(tags);
            }
            Ok(a)
        })();
        self.mail_write(
            "mailThreadBatchUpdate",
            "batch_update_mailbox_threads",
            args,
        )
        .await
    }

    /// 删除会话，**不可撤销**（dws `mail thread trash` → `mail/trash_mailbox_thread`）。
    pub async fn mail_thread_trash(&self, email: &str, id: &str) -> ApiResult {
        let args =
            (|| Ok(json!({ "email": required(email, "email")?, "id": required(id, "id")? })))();
        self.mail_write("mailThreadTrash", "trash_mailbox_thread", args)
            .await
    }

    /// 批量删除会话，最多 100 个，**不可撤销**（dws `mail thread batch-trash` → `mail/batch_trash_mailbox_threads`）。
    pub async fn mail_thread_batch_trash(&self, email: &str, ids: impl StrList) -> ApiResult {
        let ids = recipients(&ids.into_vec());
        let args = (|| {
            let email = required(email, "email")?;
            if ids.is_empty() {
                return Err(DtError::validation("ids 不能为空"));
            }
            if ids.len() > 100 {
                return Err(DtError::validation(format!(
                    "ids 最多支持 100 个会话 ID，收到: {}",
                    ids.len()
                )));
            }
            Ok(json!({ "email": email, "ids": ids }))
        })();
        self.mail_write("mailThreadBatchTrash", "batch_trash_mailbox_threads", args)
            .await
    }

    /* ================================================================ */
    /* 文件夹 / 标签                                                    */
    /* ================================================================ */

    /// 列出顶层或某父文件夹下的子文件夹（dws `mail +folder-list` / `mail folder list` → `mail/list_folders`）。只读。
    /// `data = { count, folders: [{id, name, parentId}], raw }`。
    pub async fn mail_folder_list(&self, email: &str, folder: Option<&str>) -> ApiResult {
        const TOOL: &str = "list_folders";
        let r = async {
            let mut a = json!({ "email": required(email, "email")? });
            if let Some(f) = folder {
                a["folderId"] = json!(f);
            }
            let data = self.mail_call(TOOL, a).await?;
            let rows = project_collection(
                &data,
                "mail/list_folders",
                "folders",
                &["id"],
                &[
                    ("id", &["id"]),
                    ("name", &["displayName"]),
                    ("parentId", &["parentFolderId"]),
                ],
            )?;
            Ok(list_payload("folders", rows, data))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 创建文件夹（dws `mail folder create` → `mail/create_mail_folder`）。`parent` 省略建顶层文件夹。
    pub async fn mail_folder_create(
        &self,
        email: &str,
        name: &str,
        parent: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a =
                json!({ "email": required(email, "email")?, "name": required(name, "name")? });
            if let Some(p) = parent.filter(|p| !p.is_empty()) {
                a["folder"] = json!(p);
            }
            Ok(a)
        })();
        self.mail_write("mailFolderCreate", "create_mail_folder", args)
            .await
    }

    /// 删除文件夹（dws `mail folder delete` → `mail/delete_mail_folder`）。
    pub async fn mail_folder_delete(&self, email: &str, id: &str) -> ApiResult {
        let args =
            (|| Ok(json!({ "email": required(email, "email")?, "id": required(id, "id")? })))();
        self.mail_write("mailFolderDelete", "delete_mail_folder", args)
            .await
    }

    /// 重命名文件夹（dws `mail folder update` → `mail/update_mail_folder`）。
    pub async fn mail_folder_update(&self, email: &str, id: &str, name: &str) -> ApiResult {
        let args = (|| {
            Ok(
                json!({ "email": required(email, "email")?, "id": required(id, "id")?, "name": required(name, "name")? }),
            )
        })();
        self.mail_write("mailFolderUpdate", "update_mail_folder", args)
            .await
    }

    /// 列出邮件标签（dws `mail +tag-list` / `mail tag list` → `mail/list_tags`）。只读。
    /// `data = { count, tags: [{id, name, parentId}], raw }`。
    pub async fn mail_tag_list(&self, email: &str) -> ApiResult {
        const TOOL: &str = "list_tags";
        let r = async {
            let data = self
                .mail_call(TOOL, json!({ "email": required(email, "email")? }))
                .await?;
            let rows = project_collection(
                &data,
                "mail/list_tags",
                "tags",
                &["id"],
                &[
                    ("id", &["id"]),
                    ("name", &["name"]),
                    ("parentId", &["parentId"]),
                ],
            )?;
            Ok(list_payload("tags", rows, data))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 创建标签（dws `mail tag create` → `mail/create_mail_tag`）。`parent_id` 省略建顶层标签。
    pub async fn mail_tag_create(
        &self,
        email: &str,
        name: &str,
        parent_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a =
                json!({ "email": required(email, "email")?, "name": required(name, "name")? });
            if let Some(p) = parent_id.filter(|p| !p.is_empty()) {
                a["parentId"] = json!(p);
            }
            Ok(a)
        })();
        self.mail_write("mailTagCreate", "create_mail_tag", args)
            .await
    }

    /// 删除标签（dws `mail tag delete` → `mail/delete_mail_tag`）。
    pub async fn mail_tag_delete(&self, email: &str, id: &str) -> ApiResult {
        let args =
            (|| Ok(json!({ "email": required(email, "email")?, "id": required(id, "id")? })))();
        self.mail_write("mailTagDelete", "delete_mail_tag", args)
            .await
    }

    /// 重命名标签（dws `mail tag update` → `mail/update_mail_tag`）。
    pub async fn mail_tag_update(&self, email: &str, id: &str, name: &str) -> ApiResult {
        let args = (|| {
            Ok(
                json!({ "email": required(email, "email")?, "id": required(id, "id")?, "name": required(name, "name")? }),
            )
        })();
        self.mail_write("mailTagUpdate", "update_mail_tag", args)
            .await
    }

    /* ================================================================ */
    /* 邮箱用户                                                         */
    /* ================================================================ */

    /// 按关键词或工号搜企业邮箱用户（dws `mail +user-search` / `mail user search` → `mail/search_mail_users`）。只读。
    /// `data = { count, users: [{name, email, employeeNo, userId}], complete, nextCursor?, raw }`。
    pub async fn mail_user_search(&self, o: MailUserSearchOptions) -> ApiResult {
        const TOOL: &str = "search_mail_users";
        const OP: &str = "mail/search_mail_users";
        let r = async {
            for (name, v) in [("keyword", &o.keyword), ("employee_no", &o.employee_no)] {
                if v.as_deref().is_some_and(|s| s.trim().is_empty()) {
                    return Err(DtError::validation(format!("{name} 显式提供时不能为空")));
                }
            }
            if o.keyword.is_none() && o.employee_no.is_none() {
                return Err(DtError::validation(
                    "keyword 和 employee_no 至少需要一个非空值",
                ));
            }
            let mut a = Map::new();
            if let Some(k) = &o.keyword {
                a.insert("keyword".into(), json!(k));
            }
            if let Some(n) = &o.employee_no {
                a.insert("employeeNo".into(), json!(n));
            }
            if let Some(e) = &o.email {
                a.insert("email".into(), json!(e));
            }
            if let Some(c) = &o.cursor {
                a.insert("cursor".into(), json!(c));
            }
            if let Some(l) = o.limit {
                a.insert("size".into(), json!(check_size(l, "limit")?.to_string()));
            }
            let data = self.mail_call(TOOL, Value::Object(a)).await?;
            let users = project_collection(
                &data,
                OP,
                "users",
                &["id", "email"],
                &[
                    ("name", &["name"]),
                    ("email", &["email"]),
                    ("employeeNo", &["employeeNo"]),
                    ("userId", &["id"]),
                ],
            )?;
            let (complete, next) = page(&data, OP, "", o.cursor.as_deref())?;
            Ok(page_payload("users", users, complete, next, data))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 按完整企业邮箱精确查员工（dws `mail user get` → `mail/get_user_by_org_email`）。只读。
    /// 要求 `success=true`；`result.uid` 为空 / 缺失表示没找到。
    pub async fn mail_user_get(&self, org_email: &str) -> ApiResult {
        const TOOL: &str = "get_user_by_org_email";
        let r = async {
            let e = required(org_email, "org_email")?;
            let d = self
                .mail_fetch_lookup(TOOL, json!({ "orgEmail": e }))
                .await?;
            if let Some(res) = d.get("result") {
                if !check_employee(res) {
                    return Err(DtError::api(format!(
                        "{TOOL} returned an invalid employee result"
                    )));
                }
            }
            Ok(d)
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    async fn mail_fetch_lookup(&self, tool: &str, args: Value) -> DtResult<Value> {
        let d = self.mail_call(tool, args).await?;
        if !d.is_object() {
            return Err(DtError::api(format!(
                "{tool} returned an invalid result object"
            )));
        }
        if d.get("success") != Some(&Value::Bool(true)) {
            return Err(DtError::api(format!("{tool} did not return success=true")));
        }
        Ok(d)
    }

    /// 按 1-100 个完整企业邮箱批量查员工（dws `mail user batch-get` → `mail/batch_get_users_by_org_emails`）。只读。
    /// 全部确认时 `data = { success, result: { users, notFoundOrgEmails } }`；后端因单个非法邮箱拒绝整批时
    /// 逐个 `get_user_by_org_email` 兜底；有失败 / 无法确认的项时 `ok=false`，`data = { total, succeeded, failed, unknown }`。
    pub async fn mail_user_batch_get(&self, org_emails: impl StrList) -> ApiResult {
        const TOOL: &str = "batch_get_users_by_org_emails";
        let emails: Vec<String> = org_emails
            .into_vec()
            .iter()
            .flat_map(|s| s.split(',').map(str::to_string).collect::<Vec<_>>())
            .collect();
        if emails.is_empty() || emails.len() > 100 {
            return fail(
                TOOL,
                DtError::validation(
                    "org_emails must contain 1 to 100 addresses before deduplication",
                ),
            );
        }
        let mut items: Vec<BatchItem> = Vec::new();
        let mut by_email: HashMap<String, usize> = HashMap::new();
        for (i, e) in emails.iter().enumerate() {
            let e = e.trim();
            if e.is_empty() {
                items.push(BatchItem {
                    id: format!("org-emails[{i}]"),
                    failure: Some(
                        json!({ "type": "validation", "message": "email must not be empty" }),
                    ),
                    ..Default::default()
                });
                continue;
            }
            let key = e.to_lowercase();
            if let std::collections::hash_map::Entry::Vacant(slot) = by_email.entry(key) {
                slot.insert(items.len());
                items.push(BatchItem {
                    id: e.into(),
                    email: e.into(),
                    ..Default::default()
                });
            }
        }
        for it in items.iter_mut().filter(|it| it.email.is_empty()) {
            while by_email.contains_key(&it.id.to_lowercase()) {
                it.id = format!("empty:{}", it.id);
            }
        }
        let request: Vec<String> = emails
            .iter()
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty())
            .collect();
        let data = match self
            .mail_fetch_lookup(TOOL, json!({ "orgEmails": request }))
            .await
        {
            Ok(d) => d,
            Err(e) if !rejected_address(&e) => return fail(TOOL, e),
            Err(_) => {
                for i in 0..items.len() {
                    if items[i].failure.is_some() {
                        continue;
                    }
                    let email = items[i].email.clone();
                    let single = match self
                        .mail_fetch_lookup("get_user_by_org_email", json!({ "orgEmail": email }))
                        .await
                    {
                        Ok(s) => s,
                        Err(e) if global_failure(&e) => return batch_result(&items, Some(e)),
                        Err(e) => {
                            items[i].failure =
                                Some(json!({ "type": "api", "message": e.to_string() }));
                            continue;
                        }
                    };
                    let user = match single.get("result") {
                        None | Some(Value::Null) => {
                            items[i].not_found = true;
                            continue;
                        }
                        Some(u @ Value::Object(_)) => u.clone(),
                        Some(_) => continue,
                    };
                    let uid = match user.get("uid") {
                        None | Some(Value::Null) => None,
                        Some(v) => match v.as_i64() {
                            Some(n) => Some(n),
                            None => continue,
                        },
                    };
                    if uid.is_none_or(|u| u <= 0) {
                        items[i].not_found = true;
                        continue;
                    }
                    if let Some(raw) = user.get("orgEmail") {
                        if !raw.as_str().is_some_and(|r| r.eq_ignore_ascii_case(&email)) {
                            continue;
                        }
                    }
                    items[i].user = Some(user);
                }
                return batch_result(&items, None);
            }
        };
        let result = data.get("result").cloned().unwrap_or(Value::Null);
        for u in result
            .get("users")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(email), Some(uid)) = (
                u.get("orgEmail").and_then(Value::as_str),
                u.get("uid").and_then(Value::as_i64),
            ) else {
                continue;
            };
            if uid <= 0 || !u.is_object() {
                continue;
            }
            if let Some(&i) = by_email.get(&email.trim().to_lowercase()) {
                if items[i].user.is_none() {
                    items[i].user = Some(u.clone());
                }
            }
        }
        for m in result
            .get("notFoundOrgEmails")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(&i) = m
                .as_str()
                .and_then(|e| by_email.get(&e.trim().to_lowercase()))
            {
                if items[i].user.is_none() {
                    items[i].not_found = true;
                }
            }
        }
        batch_result(&items, None)
    }

    /* ================================================================ */
    /* 附件                                                             */
    /* ================================================================ */

    /// 列出邮件附件（dws `mail attachment list` → `mail/list_mail_attachments`）。只读。
    pub async fn mail_attachment_list(&self, email: &str, message_id: &str) -> ApiResult {
        let args = (|| {
            Ok(
                json!({ "email": required(email, "email")?, "messageId": required(message_id, "message_id")? }),
            )
        })();
        self.mail_read("list_mail_attachments", args).await
    }

    /// 下载邮件附件（dws `mail attachment download`：查邮箱类型 → `mail/create_download_session` → HTTP GET 保存）。
    /// `output` 是工作目录内的保存目录（默认 `.`），文件名用 `name`；同名文件会被覆盖（与 dws 一致）。
    pub async fn mail_attachment_download(
        &self,
        email: &str,
        message_id: &str,
        attachment_id: &str,
        name: &str,
        output: Option<&str>,
    ) -> ApiResult {
        const TOOL: &str = "create_download_session";
        let r = async {
            let email = required(email, "email")?;
            let message_id = required(message_id, "message_id")?;
            let attachment_id = required(attachment_id, "attachment_id")?;
            let raw_name = required(name, "name")?;
            let safe = files::safe_filename(&raw_name);
            if safe.is_empty() {
                return Err(DtError::validation(format!("附件文件名 {raw_name:?} 不安全")));
            }
            let out = output.map(str::trim).filter(|o| !o.is_empty()).unwrap_or(".");
            files::validate_output(out)?;
            let boxes = self
                .mail_call("list_user_mailboxes", json!({}))
                .await
                .map_err(|e| ctx("查询邮箱列表失败", e))?;
            let account = account_type(&boxes, &email);
            let sess = self
                .mail_call(
                    TOOL,
                    json!({ "email": email, "messageId": message_id, "attachmentId": attachment_id }),
                )
                .await
                .map_err(|e| ctx("创建下载会话失败", e))?;
            let url = session_url(&sess, "downloadUrl", TOOL).map_err(|e| ctx("解析下载会话信息失败", e))?;
            let url = full_url(&account, &url);
            let cwd = self.options().cwd.clone();
            let target = format!("{}/{safe}", out.trim_end_matches(['/', '\\']));
            let dest = files::resolve_output_path(&cwd, &target, &url, true, &safe)?;
            let info = files::DownloadInfo { url, headers: vec![], preferred_name: safe };
            let n = files::download_atomically(&info, &dest, true)
                .await
                .map_err(|e| ctx("下载附件失败", e))?;
            Ok(json!({ "path": files::rel_path(&cwd, &dest), "bytes": n }))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /* ================================================================ */
    /* 模板                                                             */
    /* ================================================================ */

    /// 创建邮件模板（dws `mail template create` → `mail/create_user_message_template`）。
    /// name / subject / content 必填；`isDraft` 总是传（默认 false）。
    pub async fn mail_template_create(&self, o: MailTemplateOptions) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "email": required(&o.email, "email")?,
                "subject": required(o.subject.as_deref().unwrap_or_default(), "subject")?,
                "body": required(o.content.as_deref().unwrap_or_default(), "content")?,
                "name": required(o.name.as_deref().unwrap_or_default(), "name")?,
            });
            if let Some(f) = nonempty(&o.from) {
                a["from"] = json!(f);
            }
            let to = recipients(&o.to);
            if !to.is_empty() {
                a["toRecipients"] = json!(to);
            }
            let cc = recipients(&o.cc);
            if !cc.is_empty() {
                a["ccRecipients"] = json!(cc);
            }
            a["isDraft"] = json!(o.is_draft);
            Ok(a)
        })();
        self.mail_write("mailTemplateCreate", "create_user_message_template", args)
            .await
    }

    /// 列出邮件模板（dws `mail +template-list` / `mail template list` → `mail/list_user_message_templates`）。只读。
    /// `limit` 必填 1-100；`data = { count, templates: [{id, name, subject}], complete, nextCursor?, raw }`。
    pub async fn mail_template_list(
        &self,
        email: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> ApiResult {
        self.mail_paged_list(
            "list_user_message_templates",
            "templates",
            email,
            limit,
            cursor,
            &[
                ("id", &["id"]),
                ("name", &["name"]),
                ("subject", &["subject"]),
            ],
        )
        .await
    }

    async fn mail_paged_list(
        &self,
        tool: &str,
        collection: &str,
        email: &str,
        limit: u32,
        cursor: Option<&str>,
        fields: Fields<'_>,
    ) -> ApiResult {
        let op = tool_name(tool);
        let r = async {
            let mut a = json!({ "email": required(email, "email")?, "size": check_size(limit, "limit")?.to_string() });
            if let Some(c) = cursor {
                a["cursor"] = json!(c);
            }
            let data = self.mail_call(tool, a).await?;
            let rows = project_collection(&data, &op, collection, &["id"], fields)?;
            let (complete, next) = page(&data, &op, "", cursor)?;
            Ok(page_payload(collection, rows, complete, next, data))
        }
        .await;
        match r {
            Ok(d) => done(tool, d),
            Err(e) => fail(tool, e),
        }
    }

    /// 模板详情（dws `mail template get` → `mail/get_user_message_template`）。只读。
    pub async fn mail_template_get(&self, email: &str, id: &str) -> ApiResult {
        let args =
            (|| Ok(json!({ "email": required(email, "email")?, "id": required(id, "id")? })))();
        self.mail_read("get_user_message_template", args).await
    }

    /// 更新模板（dws `mail template update` → `mail/update_user_message_template`），仅草稿模板可更新。
    /// from / subject / content / name / to / cc 至少一个非空。`o.is_draft` 不使用。
    pub async fn mail_template_update(&self, id: &str, o: MailTemplateOptions) -> ApiResult {
        let args = (|| {
            let mut a = json!({ "email": required(&o.email, "email")?, "id": required(id, "id")? });
            let mut any = false;
            for (k, v) in [
                ("from", &o.from),
                ("subject", &o.subject),
                ("body", &o.content),
                ("name", &o.name),
            ] {
                if let Some(s) = v.as_deref().filter(|s| !s.is_empty()) {
                    any |= !s.trim().is_empty();
                    a[k] = json!(s);
                }
            }
            for (k, v) in [("toRecipients", &o.to), ("ccRecipients", &o.cc)] {
                let r = recipients(v);
                if !r.is_empty() {
                    any = true;
                    a[k] = json!(r);
                }
            }
            if !any {
                return Err(DtError::validation(
                    "至少需要指定一个更新字段：from / subject / content / name / to / cc",
                ));
            }
            Ok(a)
        })();
        let mut r = self
            .mail_write("mailTemplateUpdate", "update_user_message_template", args)
            .await;
        if !r.ok
            && r.error
                .as_deref()
                .is_some_and(|e| e.contains("Invalid parameter"))
        {
            r.error = Some(format!(
                "{}（邮箱服务端仅支持更新草稿模板；非草稿模板不可修改，请先删除后用 is_draft=true 重建）",
                r.error.unwrap_or_default()
            ));
        }
        r
    }

    /// 删除模板（dws `mail template delete` → `mail/delete_user_message_template`）。
    pub async fn mail_template_delete(&self, email: &str, id: &str) -> ApiResult {
        let args =
            (|| Ok(json!({ "email": required(email, "email")?, "id": required(id, "id")? })))();
        self.mail_write("mailTemplateDelete", "delete_user_message_template", args)
            .await
    }

    /// 创建模板并按模板 ID 读回核对名称 / 主题 / 正文 / 草稿状态（dws `mail +template-create`）。
    pub async fn mail_template_create_verified(&self, o: MailTemplateVerifiedOptions) -> ApiResult {
        const OP: &str = "mail/create_user_message_template";
        let is_draft = o.is_draft.unwrap_or(false);
        let (name, subject, body) = (
            o.name.clone().unwrap_or_default(),
            o.subject.clone().unwrap_or_default(),
            o.body.clone().unwrap_or_default(),
        );
        let args = (|| {
            if o.name.is_none() || o.subject.is_none() || o.body.is_none() {
                return Err(DtError::validation("name、subject、body 必填"));
            }
            Ok(
                json!({ "email": required(&o.email, "email")?, "name": name, "subject": subject, "body": body, "isDraft": is_draft }),
            )
        })();
        let r = self
            .mail_write("mailTemplateCreate", "create_user_message_template", args)
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let v = async {
            let written = r.data.clone().unwrap_or(Value::Null);
            require_success(&written, OP)?;
            let id = first_str(&written, &["id"]);
            if id.is_empty() {
                return Err(resp_err(OP, "missing_stable_id", "创建模板响应缺少稳定 ID"));
            }
            let t = self.mail_read_template(o.email.trim(), &id).await?;
            if first_str(&t, &["name"]) != name
                || template_subject(&t) != subject
                || template_body(&t) != body
            {
                return Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "模板读回内容与请求不一致",
                ));
            }
            let mode = ["isDraft", "draft"].iter().find_map(|k| t.get(*k));
            match mode {
                Some(Value::Bool(d)) if *d != is_draft => Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "模板读回 isDraft 与请求不一致",
                )),
                Some(Value::Bool(_)) => Ok(t),
                Some(_) => Err(resp_err(
                    OP,
                    "malformed_verification_field",
                    "模板读回 isDraft 应为布尔值",
                )),
                None if o.is_draft.is_some() => Err(resp_err(
                    OP,
                    "missing_verification_field",
                    "显式草稿模式请求缺少 isDraft 读回证据",
                )),
                None => Ok(t),
            }
        }
        .await;
        verified(r, v)
    }

    /// 更新草稿模板并按原 ID 读回核对（dws `mail +template-update`）。name / subject / body 至少一个是 Some。
    pub async fn mail_template_update_verified(&self, o: MailTemplateVerifiedOptions) -> ApiResult {
        const OP: &str = "mail/update_user_message_template";
        let id = o.id.clone().unwrap_or_default();
        let args = (|| {
            if o.name.is_none() && o.subject.is_none() && o.body.is_none() {
                return Err(DtError::validation("至少指定 name、subject、body 之一"));
            }
            let mut a =
                json!({ "email": required(&o.email, "email")?, "id": required(&id, "id")? });
            for (k, v) in [
                ("name", &o.name),
                ("subject", &o.subject),
                ("body", &o.body),
            ] {
                if let Some(s) = v {
                    a[k] = json!(s);
                }
            }
            Ok(a)
        })();
        let r = self
            .mail_write("mailTemplateUpdate", "update_user_message_template", args)
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let v = async {
            require_success(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let t = self.mail_read_template(o.email.trim(), id.trim()).await?;
            if o.name
                .as_ref()
                .is_some_and(|n| first_str(&t, &["name"]) != *n)
            {
                return Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "模板读回名称与请求不一致",
                ));
            }
            if o.subject
                .as_ref()
                .is_some_and(|s| template_subject(&t) != *s)
            {
                return Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "模板读回主题与请求不一致",
                ));
            }
            if o.body.as_ref().is_some_and(|b| template_body(&t) != *b) {
                return Err(resp_err(
                    OP,
                    "verification_mismatch",
                    "模板读回正文与请求不一致",
                ));
            }
            Ok(t)
        }
        .await;
        verified(r, v)
    }

    /* ================================================================ */
    /* 联系人                                                           */
    /* ================================================================ */

    fn mail_contact_fields(a: &mut Value, o: &MailContactOptions) {
        for (k, v) in [
            ("firstName", &o.first_name),
            ("middleName", &o.middle_name),
            ("lastName", &o.last_name),
            ("displayName", &o.display_name),
        ] {
            if let Some(s) = v.as_deref().filter(|s| !s.is_empty()) {
                a[k] = json!(s);
            }
        }
    }

    /// 创建邮件联系人（dws `mail contact create` → `mail/create_user_mail_contact`）。`contact_email` 必填。
    pub async fn mail_contact_create(&self, email: &str, o: MailContactOptions) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "email": required(email, "email")?,
                "contactEmail": required(o.contact_email.as_deref().unwrap_or_default(), "contact_email")?,
            });
            Self::mail_contact_fields(&mut a, &o);
            Ok(a)
        })();
        self.mail_write("mailContactCreate", "create_user_mail_contact", args)
            .await
    }

    /// 列出邮件联系人（dws `mail +contact-list` / `mail contact list` → `mail/list_user_mail_contacts`）。只读。
    /// `limit` 必填 1-100；`data = { count, contacts: [{id, contactEmail, displayName}], complete, nextCursor?, raw }`。
    pub async fn mail_contact_list(
        &self,
        email: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> ApiResult {
        self.mail_paged_list(
            "list_user_mail_contacts",
            "contacts",
            email,
            limit,
            cursor,
            &[
                ("id", &["id"]),
                ("contactEmail", &["contactEmail", "email"]),
                ("displayName", &["displayName", "name"]),
            ],
        )
        .await
    }

    /// 更新邮件联系人（dws `mail contact update` → `mail/update_user_mail_contact`）。
    pub async fn mail_contact_update(
        &self,
        email: &str,
        contact_id: &str,
        o: MailContactOptions,
    ) -> ApiResult {
        let args = (|| {
            let mut a = json!({ "email": required(email, "email")?, "contactId": required(contact_id, "contact_id")? });
            if let Some(c) = o.contact_email.as_deref().filter(|s| !s.is_empty()) {
                a["contactEmail"] = json!(c);
            }
            Self::mail_contact_fields(&mut a, &o);
            Ok(a)
        })();
        self.mail_write("mailContactUpdate", "update_user_mail_contact", args)
            .await
    }

    /// 批量删除邮件联系人（dws `mail contact batch-delete` → `mail/batch_delete_user_mail_contacts`）。
    pub async fn mail_contact_batch_delete(
        &self,
        email: &str,
        contact_ids: impl StrList,
    ) -> ApiResult {
        let ids = recipients(&contact_ids.into_vec());
        let args = (|| {
            let email = required(email, "email")?;
            if ids.is_empty() {
                return Err(DtError::validation("contact_ids 不能为空"));
            }
            Ok(json!({ "email": email, "contactIds": ids }))
        })();
        self.mail_write(
            "mailContactBatchDelete",
            "batch_delete_user_mail_contacts",
            args,
        )
        .await
    }

    /* ================================================================ */
    /* 自动回复 / 收信规则 / 黑白名单                                    */
    /* ================================================================ */

    /// 自动回复配置（dws `mail auto-reply get` → `mail/get_auto_reply`）。只读。
    pub async fn mail_auto_reply_get(&self, email: &str) -> ApiResult {
        let args = required(email, "email").map(|e| json!({ "email": e }));
        self.mail_read("get_auto_reply", args).await
    }

    /// 设置自动回复（dws `mail auto-reply update` → `mail/update_auto_reply`）。
    pub async fn mail_auto_reply_update(&self, email: &str, o: MailAutoReplyOptions) -> ApiResult {
        let args = (|| {
            Ok(json!({
                "email": required(email, "email")?,
                "enabled": o.enabled,
                "startTime": required(&o.start, "start")?,
                "endTime": required(&o.end, "end")?,
                "scope": required(&o.scope, "scope")?,
                "content": required(&o.content, "content")?,
            }))
        })();
        self.mail_write("mailAutoReplyUpdate", "update_auto_reply", args)
            .await
    }

    /// 个人收信规则（dws `mail rule list` → `mail/list_mail_rules`）。只读。
    pub async fn mail_rule_list(&self, email: &str) -> ApiResult {
        let args = required(email, "email").map(|e| json!({ "email": e }));
        self.mail_read("list_mail_rules", args).await
    }

    fn mail_rule_args(email: &str, id: Option<&str>, o: &MailRuleOptions) -> DtResult<Value> {
        let mut a = json!({ "email": required(email, "email")? });
        if let Some(id) = id {
            a["id"] = json!(required(id, "id")?);
        }
        a["name"] = json!(required(&o.name, "name")?);
        a["enabled"] = json!(o.enabled);
        if let Some(c) = &o.conditions {
            validate_rule_conditions(c)?;
            a["conditions"] = c.clone();
        }
        if !o.actions.is_array() {
            return Err(DtError::validation("actions 必须是 JSON 数组"));
        }
        a["actions"] = o.actions.clone();
        Ok(a)
    }

    /// 创建收信规则（dws `mail rule create` → `mail/create_mail_rule`）。
    /// `conditions` 每项的 object / operation 组合按 dws 校验（from/to: include|exclude|oneof|noneof，
    /// subject: include|exclude，attachment: exist，x-aliyun-size: greater|less）。
    pub async fn mail_rule_create(&self, email: &str, o: MailRuleOptions) -> ApiResult {
        let args = Self::mail_rule_args(email, None, &o);
        self.mail_write("mailRuleCreate", "create_mail_rule", args)
            .await
    }

    /// 更新收信规则（dws `mail rule update` → `mail/update_mail_rule`）。
    pub async fn mail_rule_update(&self, email: &str, id: &str, o: MailRuleOptions) -> ApiResult {
        let args = Self::mail_rule_args(email, Some(id), &o);
        self.mail_write("mailRuleUpdate", "update_mail_rule", args)
            .await
    }

    /// 删除收信规则（dws `mail rule delete` → `mail/delete_mail_rule`）。
    pub async fn mail_rule_delete(&self, email: &str, id: &str) -> ApiResult {
        let args =
            (|| Ok(json!({ "email": required(email, "email")?, "id": required(id, "id")? })))();
        self.mail_write("mailRuleDelete", "delete_mail_rule", args)
            .await
    }

    /// 调整收信规则顺序（dws `mail rule adjust` → `mail/adjust_mail_rule`）。`direction`：up / down。
    pub async fn mail_rule_adjust(&self, email: &str, id: &str, direction: &str) -> ApiResult {
        let args = (|| {
            Ok(json!({
                "email": required(email, "email")?,
                "id": required(id, "id")?,
                "direction": required(direction, "direction")?,
            }))
        })();
        self.mail_write("mailRuleAdjust", "adjust_mail_rule", args)
            .await
    }

    /// 个人收信白名单（dws `mail allow-list list` → `mail/list_mailbox_allowlist`）。只读。
    pub async fn mail_allow_list(&self, email: &str) -> ApiResult {
        let args = required(email, "email").map(|e| json!({ "email": e }));
        self.mail_read("list_mailbox_allowlist", args).await
    }

    /// 添加白名单（dws `mail allow-list add` → `mail/add_mailbox_allowlist`）。`entries` 是邮件地址或 `@域名`。
    pub async fn mail_allow_list_add(&self, email: &str, entries: impl StrList) -> ApiResult {
        self.mail_entries("mailAllowListAdd", "add_mailbox_allowlist", email, entries)
            .await
    }

    /// 移除白名单（dws `mail allow-list remove` → `mail/remove_mailbox_allowlist`）。
    pub async fn mail_allow_list_remove(&self, email: &str, entries: impl StrList) -> ApiResult {
        self.mail_entries(
            "mailAllowListRemove",
            "remove_mailbox_allowlist",
            email,
            entries,
        )
        .await
    }

    /// 个人收信黑名单（dws `mail block-list list` → `mail/list_mailbox_blocklist`）。只读。
    pub async fn mail_block_list(&self, email: &str) -> ApiResult {
        let args = required(email, "email").map(|e| json!({ "email": e }));
        self.mail_read("list_mailbox_blocklist", args).await
    }

    /// 添加黑名单（dws `mail block-list add` → `mail/add_mailbox_blocklist`）。
    pub async fn mail_block_list_add(&self, email: &str, entries: impl StrList) -> ApiResult {
        self.mail_entries("mailBlockListAdd", "add_mailbox_blocklist", email, entries)
            .await
    }

    /// 移除黑名单（dws `mail block-list remove` → `mail/remove_mailbox_blocklist`）。
    pub async fn mail_block_list_remove(&self, email: &str, entries: impl StrList) -> ApiResult {
        self.mail_entries(
            "mailBlockListRemove",
            "remove_mailbox_blocklist",
            email,
            entries,
        )
        .await
    }

    async fn mail_entries(
        &self,
        label: &str,
        tool: &str,
        email: &str,
        entries: impl StrList,
    ) -> ApiResult {
        let entries = recipients(&entries.into_vec());
        let args = (|| {
            let email = required(email, "email")?;
            if entries.is_empty() {
                return Err(DtError::validation("entries 不能为空"));
            }
            Ok(json!({ "email": email, "entries": entries }))
        })();
        self.mail_write(label, tool, args).await
    }

    /* ================================================================ */
    /* 邮箱日历                                                         */
    /* ================================================================ */

    /// 用户可访问的邮箱日历（dws `mail calendar list` → `mail/list_mailbox_calendars`）。只读。
    pub async fn mail_calendar_list(&self, email: &str) -> ApiResult {
        let args = required(email, "email").map(|e| json!({ "email": e }));
        self.mail_read("list_mailbox_calendars", args).await
    }

    /// 日历时间范围内的日程（dws `mail calendar-event list` → `mail/list_mailbox_calendar_events`）。只读。
    /// `id` 是日历文件夹 ID；`start` / `end` 是 UTC 时间字符串。
    pub async fn mail_calendar_events(
        &self,
        email: &str,
        id: &str,
        start: &str,
        end: &str,
        cursor: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "email": required(email, "email")?,
                "id": required(id, "id")?,
                "startTime": required(start, "start")?,
                "endTime": required(end, "end")?,
            });
            if let Some(c) = cursor.filter(|c| !c.is_empty()) {
                a["cursor"] = json!(c);
            }
            Ok(a)
        })();
        self.mail_read("list_mailbox_calendar_events", args).await
    }

    /* ================================================================ */
    /* 摘要类快捷命令（dws shortcut/smart）                              */
    /* ================================================================ */

    /// 收件箱摘要或按 KQL 筛选（dws `mail +triage` → `mail/search_emails`）。只读。
    /// 不给 `query` 时自动定位收件箱；`limit` 1-100，默认 20。
    /// `data = { count, messages: [{messageId, subject, from, date}], complete, nextCursor?, raw }`。
    pub async fn mail_triage(
        &self,
        query: Option<&str>,
        email: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let r = async {
            let size = check_size(limit.unwrap_or(20), "limit")?;
            let email = self.mail_resolve_mailbox(email).await?;
            let query = match query.filter(|q| !q.is_empty()) {
                Some(q) => q.to_string(),
                None => format!("folderId:{}", self.mail_inbox_folder(&email).await?),
            };
            self.mail_search_summary(
                &email,
                &query,
                size,
                cursor,
                &["id"],
                &["receivedDateTime", "date", "sentDateTime"],
            )
            .await
        }
        .await;
        match r {
            Ok(d) => done("search_emails", d),
            Err(e) => fail("search_emails", e),
        }
    }

    /// 按 KQL 搜邮件并投影摘要（dws `mail +search-mail` → `mail/search_emails`）。只读。`size` 1-100，默认 20。
    pub async fn mail_search(
        &self,
        query: &str,
        email: Option<&str>,
        size: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let r = async {
            let q = required(query, "query")?;
            let size = check_size(size.unwrap_or(20), "size")?;
            let email = self.mail_resolve_mailbox(email).await?;
            self.mail_search_summary(&email, &q, size, cursor, SMART_ID_KEYS, SMART_DATE_KEYS)
                .await
        }
        .await;
        match r {
            Ok(d) => done("search_emails", d),
            Err(e) => fail("search_emails", e),
        }
    }

    /// 未读邮件摘要（dws `mail +unread-mail`：KQL `isRead:false` 调 `mail/search_emails`）。只读，不改已读状态。
    pub async fn mail_unread(
        &self,
        email: Option<&str>,
        size: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let r = async {
            let size = check_size(size.unwrap_or(20), "size")?;
            let email = self.mail_resolve_mailbox(email).await?;
            self.mail_search_summary(
                &email,
                "isRead:false",
                size,
                cursor,
                SMART_ID_KEYS,
                SMART_DATE_KEYS,
            )
            .await
        }
        .await;
        match r {
            Ok(d) => done("search_emails", d),
            Err(e) => fail("search_emails", e),
        }
    }

    async fn mail_search_summary(
        &self,
        email: &str,
        query: &str,
        size: u32,
        cursor: Option<&str>,
        id_keys: &[&str],
        date_keys: &[&str],
    ) -> DtResult<Value> {
        const OP: &str = "mail/search_emails";
        let mut a = json!({ "email": email, "query": query, "size": size.to_string() });
        if let Some(c) = cursor {
            a["cursor"] = json!(c);
        }
        let data = self.mail_call("search_emails", a).await?;
        let mut rows = Vec::new();
        for m in search_rows(&data, OP)? {
            rows.push(json!({
                "messageId": first_str(&m, id_keys),
                "subject": first_str(&m, &["subject", "title", "topic"]),
                "from": mail_from(&m)?,
                "date": first_any(&m, date_keys),
            }));
        }
        let (complete, next) = page(&data, OP, "", cursor)?;
        Ok(page_payload("messages", rows, complete, next, data))
    }

    /// 近期邮件会话摘要（dws `mail +recent-mail` → `mail/list_mailbox_threads`）。只读。
    /// 不给 `folder` 时自动定位收件箱；`limit` 1-100，默认 20。
    /// `data = { count, mails: [{subject, from, date, threadId}], complete, nextCursor?, raw }`。
    pub async fn mail_recent(
        &self,
        email: Option<&str>,
        folder: Option<&str>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult {
        const TOOL: &str = "list_mailbox_threads";
        const OP: &str = "mail/list_mailbox_threads";
        let r = async {
            let size = check_size(limit.unwrap_or(20), "limit")?;
            let email = self.mail_resolve_mailbox(email).await?;
            let folder = match folder.filter(|f| !f.is_empty()) {
                Some(f) => f.to_string(),
                None => self.mail_inbox_folder(&email).await?,
            };
            let mut a = json!({ "email": email, "folderId": folder, "size": size });
            if let Some(c) = cursor {
                a["cursor"] = json!(c);
            }
            let data = self.mail_call(TOOL, a).await?;
            let mut rows = Vec::new();
            for t in rows_with_id(&data, OP, "result.conversations", &["id"])? {
                rows.push(json!({
                    "subject": first_str(&t, &["subject", "title", "topic"]),
                    "from": thread_senders(&t)?,
                    "date": first_any(&t, &["lastModifiedDateTime", "date", "sentTime", "sentDate", "receivedDate", "createTime"]),
                    "threadId": first_str(&t, &["threadId", "id", "conversationId"]),
                }));
            }
            let (complete, next) = page(&data, OP, "result", cursor)?;
            Ok(page_payload("mails", rows, complete, next, data))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }

    /// 按姓名 / 花名 / 邮箱片段搜邮箱联系人并投影（dws `mail +find-mail-user` → `mail/search_mail_users`）。只读。
    /// `data = { count, users: [{name, nickname, email?, employeeNo, jobTitle, workLocation, id?}], complete, nextCursor?, raw }`。
    pub async fn mail_find_user(
        &self,
        query: &str,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> ApiResult {
        const TOOL: &str = "search_mail_users";
        const OP: &str = "mail/search_mail_users";
        let r = async {
            let mut a = json!({ "keyword": required(query, "query")? });
            if let Some(l) = limit {
                a["size"] = json!(check_size(l, "limit")?.to_string());
            }
            if let Some(c) = cursor {
                a["cursor"] = json!(c);
            }
            let data = self.mail_call(TOOL, a).await?;
            let mut rows = Vec::new();
            for u in require_collection(&data, OP, "users")? {
                rows.push(find_user_projection(&u)?);
            }
            let (complete, next) = page(&data, OP, "", cursor)?;
            Ok(page_payload("users", rows, complete, next, data))
        }
        .await;
        match r {
            Ok(d) => done(TOOL, d),
            Err(e) => fail(TOOL, e),
        }
    }
}

const SMART_ID_KEYS: &[&str] = &["messageId", "id", "mailId", "emailId", "internetMessageId"];
const SMART_DATE_KEYS: &[&str] = &[
    "date",
    "sentDate",
    "receivedDate",
    "sentTime",
    "internalDate",
    "createTime",
];

/// dws `findMailUserProjection`。
fn find_user_projection(u: &Value) -> DtResult<Value> {
    const OP: &str = "mail/search_mail_users";
    let mut p = json!({
        "name": first_str(u, &["name", "displayName", "userName", "nick"]),
        "nickname": first_str(u, &["nickname", "nick", "displayName"]),
        "employeeNo": first_any(u, &["employeeNo", "employeeNumber", "jobNumber"]),
        "jobTitle": first_str(u, &["jobTitle", "title", "position"]),
        "workLocation": first_str(u, &["workLocation", "location", "workPlace"]),
    });
    let mut email = None;
    for k in ["email", "mail", "emailAddress", "address", "account"] {
        match u.get(k) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.trim().is_empty() => {}
            Some(Value::String(s)) => {
                email = Some(s.trim().to_string());
                break;
            }
            Some(_) => {
                return Err(resp_err(
                    OP,
                    "malformed_item_identity",
                    "邮箱用户 email 必须是字符串",
                ))
            }
        }
    }
    let mut id = None;
    for k in ["id", "userId", "userid"] {
        match u.get(k) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.trim().is_empty() => {}
            Some(Value::String(s)) => {
                id = Some(json!(s.trim()));
                break;
            }
            Some(n @ Value::Number(_)) => {
                id = Some(n.clone());
                break;
            }
            Some(_) => {
                return Err(resp_err(
                    OP,
                    "malformed_item_identity",
                    "邮箱用户 id 必须是字符串或数字",
                ))
            }
        }
    }
    if email.is_none() && id.is_none() {
        return Err(resp_err(
            OP,
            "missing_item_identity",
            "邮箱用户缺少非空 id 或 email",
        ));
    }
    if let Some(e) = email {
        p["email"] = json!(e);
    }
    if let Some(i) = id {
        p["id"] = i;
    }
    Ok(p)
}

/// 写成功后的读回核对结果：通过时 `data` 换成读回对象；失败时 `ok=false`，`data.receipt` 保留写回执。
fn verified(r: ApiResult, v: DtResult<Value>) -> ApiResult {
    match v {
        Ok(m) => ApiResult {
            data: Some(json!({ "value": m })),
            ..r
        },
        Err(e) => ApiResult {
            ok: false,
            error: Some(format!("写入已提交，但读回核对失败：{}", e.message)),
            error_code: e.code,
            data: Some(json!({ "receipt": r.data })),
            ..r
        },
    }
}
