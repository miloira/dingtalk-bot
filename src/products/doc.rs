//! dws `doc` 产品（钉钉在线文档）：搜索 / 列表、读取（全文 / 局部 / 关键词 / 章节）、创建、追加 / 覆盖 / 块级编辑、
//! 版本快照与回滚、模板、评论（全文 / 划词 / 回复 / 表情 / 解决 / 批量查询）、导入导出、正文媒体与封面、背景色、
//! 协作权限与分享、白板卡片、本地草稿检查。
//!
//! 移植自 dws `internal/shortcut/doc/*.go`（`doc +create` 等快捷命令）、`internal/shortcut/docresolver`、
//! `internal/shortcut/smart/{doc_access,doc_append,find_doc,share_doc}.go`，以及 `internal/helpers/doc*.go`、
//! `comment_base.go`、`import_flow.go` 里快捷命令没有覆盖的原子命令（`doc info`、`doc block ...`、
//! `doc whiteboard insert`、`doc style get`、`doc import get`、`doc comment batch-query/resolve/restore/react-reply/list-replies`）。
//! 方法注释第一行标了对应的 dws 命令。
//!
//! 评论类工具走独立产品 `doc-comment`，私信分享走 `chat`，默认导入位置解析走 `drive`。
//!
//! 写操作走 [`crate::DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。多步写操作在 dry_run 时
//! 只做本地校验并返回计划（`dry_run=true`），不发出任何写请求。复合命令失败时 `error_code` 是 dws 的 reason，
//! `data` 里带 dws 错误详情（已完成步骤、补偿建议等）。
//!
//! 与 dws 的差异（库调用场景）：`--content -`（stdin）不支持，`@相对路径` 支持；`--from-clipboard` 不支持；
//! Markdown 回读校验用 pulldown-cmark 做结构指纹，近似 dws 的 goldmark 语义比较；长 Markdown 分片只在空行处切分，
//! 不做表头 / 代码围栏修复（超长单块按行硬切）；JSONML 只做结构校验，不做 dws 的完整 Schema 校验与自动修复。
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{files, DtError, DtResult, ErrorKind};
use crate::products::oa::common::verr;

mod content;
mod manage;
mod media;

pub use content::*;
pub use manage::*;
pub use media::*;

/// 文档产品 ID。
const P: &str = "doc";
/// 评论产品 ID（独立 MCP 端点）。
const PC: &str = "doc-comment";
/// 回读校验的等待间隔（dws `docVerifyDelays`）。
const VERIFY_DELAYS_MS: [u64; 6] = [250, 500, 1000, 2000, 4000, 8000];
/// `list_document_blocks` 全量回读的分页大小与上限。
const BLOCK_PAGE: i64 = 50;
const BLOCK_MAX: i64 = 5000;
/// Markdown 分片上限（dws `DefaultMarkdownChunkRunes`）。
const CHUNK_RUNES: usize = 30000;
/// 草稿检查 / Markdown 校验上限 2MiB。
const MARKDOWN_VERIFY_MAX: usize = 2 * 1024 * 1024;

/* ------------------------------------------------------------------ */
/* 错误与结果                                                          */
/* ------------------------------------------------------------------ */

/// 带 dws 错误详情的失败。
#[derive(Debug, Clone)]
struct Fail {
    err: DtError,
    details: Option<Value>,
}

impl From<DtError> for Fail {
    fn from(err: DtError) -> Self {
        Fail { err, details: None }
    }
}

type R<T> = Result<T, Fail>;

fn fail_with(err: DtError, details: Value) -> Fail {
    Fail {
        err,
        details: Some(details),
    }
}

const DRY_RUN_CODE: &str = "__doc_dry_run__";

/// dry_run：只做了本地校验，用 Fail 通道携带计划，由 [`finish`] 转成 `dry_run=true` 的成功结果。
fn dry(bot: &DingTalkBot, label: &str, tool: &str, data: Value) -> Fail {
    bot.log(
        json!({ "dir": "out", "dryRun": true, "action": label, "tool": format!("{P}/{tool}") }),
    );
    Fail {
        err: DtError::api("dry_run").with_code(DRY_RUN_CODE),
        details: Some(data),
    }
}

/// 结果 → ApiResult（失败时 `data` 带详情）。
fn finish(product: &str, tool: &str, r: R<Value>) -> ApiResult {
    match r {
        Ok(v) => ApiResult {
            ok: true,
            data: Some(v),
            tool: Some(format!("{product}/{tool}")),
            ..Default::default()
        },
        Err(f) if f.err.code.as_deref() == Some(DRY_RUN_CODE) => ApiResult {
            ok: true,
            dry_run: true,
            data: f.details,
            tool: Some(format!("{product}/{tool}")),
            ..Default::default()
        },
        Err(f) => ApiResult {
            tool: Some(format!("{product}/{tool}")),
            data: f.details,
            ..ApiResult::err(&f.err)
        },
    }
}

/// dws `docEnvelope`。
fn envelope(operation: &str, data: Value, steps: Vec<Value>) -> Value {
    json!({
        "contractVersion": "doc.operation.v1",
        "ok": true,
        "status": "success",
        "complete": true,
        "operation": operation,
        "steps": steps,
        "data": data,
        "warnings": [],
        "compensation": { "available": false, "reason": "" },
    })
}

fn step(name: &str, status: &str) -> Value {
    json!({ "name": name, "status": status })
}

/// dws `docPartialWriteError`。
#[allow(clippy::too_many_arguments)]
fn partial(
    operation: &str,
    reason: &str,
    stage: &str,
    message: &str,
    cause: Option<&DtError>,
    data: Value,
    steps: Vec<Value>,
    compensation: Value,
) -> Fail {
    let mut d = json!({
        "contractVersion": "doc.operation.v1",
        "status": "partial_success",
        "operation": operation,
        "stage": stage,
        "executionStarted": true,
        "retryable": false,
        "data": data,
        "steps": steps,
        "compensation": compensation,
    });
    if let Some(c) = cause {
        d["cause"] = json!(c.message);
    }
    fail_with(DtError::api(message).with_code(reason), d)
}

/// dws `docVerificationError`。
fn verification_failed(operation: &str, node: &str, cause: &DtError, steps: Vec<Value>) -> Fail {
    partial(
        operation,
        "doc_write_verification_failed",
        "verify",
        "文档写入已经执行，但回读验证失败；请先检查当前内容，不要直接重试写入",
        Some(cause),
        json!({ "nodeId": node, "verified": false }),
        steps,
        json!({ "available": false, "reason": "inspect the current document before choosing recovery" }),
    )
}

/// dws `docVerificationUnavailableError`。
fn verification_unavailable(
    operation: &str,
    node: &str,
    cause: &DtError,
    steps: Vec<Value>,
) -> Fail {
    partial(
        operation,
        "doc_write_verification_unavailable",
        "verify",
        "文档写入已执行，但回读确认失败（非内容不一致）；写入可能已生效，请先读取目标文档确认实际内容，再决定是否恢复",
        Some(cause),
        json!({ "nodeId": node, "verified": false }),
        steps,
        json!({ "available": false, "reason": "re-read the document to confirm whether the write landed" }),
    )
}

/// dws `docUnknownWriteError` + `classifyDocWriteFailure`：写调用失败时区分“未开始 / 无权限 / 结果未知”。
fn unknown_write(operation: &str, stage: &str, node: &str, cause: DtError) -> Fail {
    if cause.kind == ErrorKind::Validation {
        return cause.into();
    }
    let code = cause.code.clone().unwrap_or_default();
    let upper = code.trim().to_uppercase();
    let details = |state: &str, started: bool| {
        json!({
            "contractVersion": "doc.operation.v1",
            "status": state, "state": state, "nodeId": node, "stage": stage,
            "operation": operation, "executionStarted": started, "cause": cause.message,
        })
    };
    if upper == "DOC_BLOCK_SEQUENCE_RECEIPT_UNCONFIRMED" {
        return fail_with(
            DtError::api(cause.message.clone()).with_code("doc_block_sequence_receipt_unconfirmed"),
            details("unknown", true),
        );
    }
    if upper == "PENDING_SUGGESTIONS_EXIST" || upper == "PENDING_SUGGESTIONS_UNAVAILABLE" {
        return fail_with(
            DtError::api(cause.message.clone()).with_code(upper.as_str()),
            details("failed", false),
        );
    }
    let reason = code.to_lowercase();
    let msg = cause.message.to_lowercase();
    let denied = reason.contains("403")
        || reason.contains("permission")
        || msg.contains("permission")
        || msg.contains("forbidden")
        || msg.contains("权限");
    if denied {
        return fail_with(
            DtError::auth("当前身份没有执行该文档操作的权限；已终止，不会重试或改走同义命令")
                .with_code("permission_denied"),
            details("failed", false),
        );
    }
    if cause.is_auth() {
        return fail_with(
            DtError::auth("当前身份认证不可用；已终止文档写入")
                .with_code("authentication_required"),
            details("failed", false),
        );
    }
    fail_with(
        DtError::api("文档写入结果未知；为避免重复创建或重复追加，已停止自动重试")
            .with_code("doc_write_commit_unknown"),
        details("unknown", true),
    )
}

/* ------------------------------------------------------------------ */
/* 小工具                                                              */
/* ------------------------------------------------------------------ */

/// 去首尾空白（dws `rt.Str` 总是 TrimSpace）。
fn t(v: &str) -> String {
    v.trim().to_string()
}

fn opt(v: &Option<String>) -> String {
    v.as_deref().map(str::trim).unwrap_or_default().to_string()
}

/// 非空值才写入。
fn put_str(m: &mut Map<String, Value>, key: &str, v: &str) {
    if !v.is_empty() {
        m.insert(key.into(), json!(v));
    }
}

fn req(v: &str, flag: &str) -> DtResult<String> {
    let s = v.trim();
    if s.is_empty() {
        return Err(verr(format!("--{flag} 不能为空")));
    }
    Ok(s.to_string())
}

/// dws `stringSliceNonEmpty`（另按逗号拆分，对应 cobra StringSlice 的 CSV 语义）。
fn non_empty_list(v: &[String]) -> Vec<String> {
    v.iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn as_obj(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

/// dws `nestedString`：先看本层键，再进 result / data / content 包装。
fn nested_string(v: &Value, keys: &[&str]) -> String {
    let Some(m) = as_obj(v) else {
        return String::new();
    };
    for k in keys {
        if let Some(s) = m.get(*k).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    for w in ["result", "data", "content"] {
        if let Some(inner) = m.get(w).filter(|x| x.is_object()) {
            let s = nested_string(inner, keys);
            if !s.is_empty() {
                return s;
            }
        }
    }
    String::new()
}

/// dws `nestedStringDeep`：任意深度第一个非空字符串。
fn nested_string_deep(v: &Value, keys: &[&str]) -> String {
    match v {
        Value::Object(m) => {
            for k in keys {
                if let Some(s) = m.get(*k).and_then(Value::as_str) {
                    if !s.trim().is_empty() {
                        return s.trim().to_string();
                    }
                }
            }
            m.values()
                .map(|c| nested_string_deep(c, keys))
                .find(|s| !s.is_empty())
                .unwrap_or_default()
        }
        Value::Array(a) => a
            .iter()
            .map(|c| nested_string_deep(c, keys))
            .find(|s| !s.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// dws `nestedMap`：剥掉 result / data 包装。
fn nested_map(v: &Value) -> &Value {
    let mut cur = v;
    loop {
        let next = ["result", "data"]
            .iter()
            .find_map(|w| cur.get(*w).filter(|x| x.is_object()));
        match next {
            Some(n) => cur = n,
            None => return cur,
        }
    }
}

/// dws `docFirst`：第一个存在的键。
fn doc_first<'a>(m: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| m.get(*k))
}

/// dws `blockIdentity`。
fn block_identity(m: &Map<String, Value>, inherited: &str) -> String {
    for k in ["blockId", "id", "uuid"] {
        if let Some(s) = m.get(k).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    inherited.to_string()
}

/// dws `docPageState`：(hasMore, hasMore 是否已知, next)。
fn page_state(v: &Value) -> (bool, bool, String) {
    fn walk(v: &Value, has: &mut bool, known: &mut bool, next: &mut String) {
        let Some(m) = v.as_object() else { return };
        if !*known {
            for k in ["hasMore", "has_more"] {
                if let Some(b) = m.get(k).and_then(Value::as_bool) {
                    *has = b;
                    *known = true;
                    break;
                }
            }
        }
        if next.is_empty() {
            if let Some(x) = doc_first(
                m,
                &[
                    "nextPageToken",
                    "nextCursor",
                    "next_page_token",
                    "nextToken",
                ],
            ) {
                *next = x.as_str().unwrap_or_default().to_string();
            }
        }
        for k in ["result", "data", "page", "pagination"] {
            if let Some(n) = m.get(k).filter(|x| x.is_object()) {
                walk(n, has, known, next);
            }
        }
    }
    let (mut has, mut known, mut next) = (false, false, String::new());
    walk(v, &mut has, &mut known, &mut next);
    (has, known, next.trim().to_string())
}

fn json_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        _ => None,
    }
}

/// dws `docPageOptions`。
#[derive(Debug, Clone)]
struct PageOpts {
    product: &'static str,
    page_all: bool,
    page_size: i64,
    max_pages: i64,
    max_items: i64,
    cursor: String,
    size_param: &'static str,
    cursor_param: &'static str,
}

impl Default for PageOpts {
    fn default() -> Self {
        PageOpts {
            product: P,
            page_all: false,
            page_size: 30,
            max_pages: 20,
            max_items: 500,
            cursor: String::new(),
            size_param: "pageSize",
            cursor_param: "pageToken",
        }
    }
}

type Project = fn(&Value) -> DtResult<Vec<Value>>;

/// dws `validateDocAutoPagination`。
fn validate_auto_pagination(
    page_all: bool,
    max_pages: Option<i64>,
    max_items: Option<i64>,
) -> DtResult<()> {
    if !page_all {
        if max_pages.is_some() || max_items.is_some() {
            return Err(verr("--max-pages/--max-items 仅与 --page-all 一起使用"));
        }
        return Ok(());
    }
    if max_pages.unwrap_or(20) <= 0 {
        return Err(verr("--max-pages 必须大于 0"));
    }
    if max_items.unwrap_or(500) <= 0 {
        return Err(verr("--max-items 必须大于 0"));
    }
    Ok(())
}

fn page_item_key(item: &Value) -> String {
    for k in ["commentKey", "nodeId", "templateId", "id", "url"] {
        if let Some(s) = item.get(k).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return format!("{k}:{}", s.trim());
            }
        }
    }
    String::new()
}

fn pagination_error(
    tool: &str,
    reason: &str,
    cause: Option<&DtError>,
    page: i64,
    items: &[Value],
    cursor: &str,
) -> Fail {
    let mut d = json!({
        "contractVersion": "doc.list.v1",
        "status": "partial_success",
        "complete": false, "truncated": true, "hasMore": true,
        "reason": reason, "stopReason": reason, "page": page, "nextCursor": cursor,
        "count": items.len(), "items": items,
        "failures": [{ "page": page, "cursor": cursor, "reason": reason }],
        "retryable": cause.is_some(),
    });
    if let Some(c) = cause {
        d["cause"] = json!(c.message);
    }
    fail_with(
        DtError::api(format!("{tool} 分页未完成，已在第 {page} 页停止"))
            .with_code(format!("doc_pagination_{reason}")),
        d,
    )
}

/* ------------------------------------------------------------------ */
/* 共享的调用 / 读取逻辑                                                 */
/* ------------------------------------------------------------------ */

impl crate::products::DocApi<'_> {
    /// 只读调用（不写日志）。
    async fn doc_rcall(&self, product: &str, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(product, tool, args).await
    }

    /// 复合命令里的单步写调用：走 [`DingTalkBot::write`]（写日志），失败转成 DtError。
    async fn doc_wcall(
        &self,
        label: &str,
        to: &Value,
        product: &str,
        tool: &str,
        args: Value,
    ) -> DtResult<Value> {
        let r = self
            .write(
                WriteMeta::new(label).to(to.clone()),
                product,
                tool,
                Ok(args),
            )
            .await;
        if r.ok {
            Ok(r.data.unwrap_or(Value::Null))
        } else {
            let mut e = DtError::api(r.error.unwrap_or_default());
            if let Some(c) = r.error_code {
                e = e.with_code(c);
            }
            Err(e)
        }
    }

    /// 单个写工具（dws `rt.CallMCP`）：参数错误也写失败日志。
    async fn doc_write(
        &self,
        label: &str,
        product: &str,
        tool: &str,
        args: DtResult<Value>,
    ) -> ApiResult {
        let to = match &args {
            Ok(a) => json!({ "nodeId": a.get("nodeId").cloned().unwrap_or(Value::Null) }),
            Err(_) => Value::Null,
        };
        self.write(WriteMeta::new(label).to(to), product, tool, args)
            .await
    }

    /// 单个读工具：参数错误直接返回。
    async fn doc_read(&self, product: &str, tool: &str, args: DtResult<Value>) -> ApiResult {
        match args {
            Ok(a) => self.read(product, tool, a).await,
            Err(e) => ApiResult {
                tool: Some(format!("{product}/{tool}")),
                ..ApiResult::err(&e)
            },
        }
    }

    /// dws `collectDocPages`：有界翻页、去重、投影，返回 `doc.list.v1` 结果。
    async fn doc_collect_pages(
        &self,
        tool: &str,
        output_key: &str,
        base: Map<String, Value>,
        project: Project,
        mut o: PageOpts,
    ) -> R<Value> {
        if o.page_size <= 0 {
            o.page_size = 30;
        }
        if o.max_pages <= 0 {
            o.max_pages = 20;
        }
        if o.max_items <= 0 {
            o.max_items = 500;
        }
        let page_limit = if o.page_all { o.max_pages } else { 1 };
        let mut items: Vec<Value> = Vec::new();
        let mut seen_items = std::collections::HashSet::new();
        let mut seen_cursors = std::collections::HashSet::new();
        let mut cursor = o.cursor.trim().to_string();
        if !cursor.is_empty() {
            seen_cursors.insert(cursor.clone());
        }
        let (mut complete, mut truncated, mut has_more) = (false, false, false);
        let mut stop_reason = String::new();
        let mut next_cursor = String::new();
        let mut pages_read = 0;
        let mut page = 1;
        while page <= page_limit {
            let remaining = o.max_items - items.len() as i64;
            let req_size = o.page_size.min(remaining);
            let mut params = base.clone();
            params.insert(o.size_param.into(), json!(req_size));
            if !cursor.is_empty() {
                params.insert(o.cursor_param.into(), json!(cursor));
            }
            let data = match self.doc_rcall(o.product, tool, Value::Object(params)).await {
                Ok(d) => d,
                Err(e) => {
                    return Err(pagination_error(
                        tool,
                        "page_read_failed",
                        Some(&e),
                        page,
                        &items,
                        &cursor,
                    ))
                }
            };
            pages_read += 1;
            let projected = project(&data)?;
            let mut page_items = Vec::new();
            let mut page_seen = std::collections::HashSet::new();
            for item in &projected {
                let key = page_item_key(item);
                if !key.is_empty() && (seen_items.contains(&key) || page_seen.contains(&key)) {
                    continue;
                }
                if !key.is_empty() {
                    page_seen.insert(key);
                }
                page_items.push(item.clone());
            }
            if page_items.len() as i64 > remaining {
                return Err(pagination_error(
                    tool,
                    "page_size_exceeded",
                    None,
                    page,
                    &items,
                    &cursor,
                ));
            }
            for item in page_items {
                let key = page_item_key(&item);
                if !key.is_empty() {
                    seen_items.insert(key);
                }
                items.push(item);
            }
            let (ph, known, next) = page_state(&data);
            next_cursor = next;
            if known {
                has_more = ph;
                complete = !ph;
            } else if !next_cursor.is_empty() {
                has_more = true;
            } else if (projected.len() as i64) < req_size {
                complete = true;
            } else {
                has_more = true;
                stop_reason = "pagination_unproven".into();
            }
            if complete {
                stop_reason = "source_complete".into();
            }
            if items.len() as i64 >= o.max_items && has_more {
                truncated = true;
                stop_reason = "max_items".into();
            }
            if truncated {
                complete = false;
                has_more = true;
            }
            if !o.page_all && !complete && stop_reason.is_empty() {
                stop_reason = "single_page".into();
            }
            if truncated || complete || !o.page_all {
                break;
            }
            if stop_reason == "pagination_unproven" {
                return Err(pagination_error(
                    tool,
                    &stop_reason,
                    None,
                    page,
                    &items,
                    &cursor,
                ));
            }
            if next_cursor.is_empty() {
                return Err(pagination_error(
                    tool,
                    "missing_next_cursor",
                    None,
                    page,
                    &items,
                    &cursor,
                ));
            }
            if seen_cursors.contains(&next_cursor) {
                return Err(pagination_error(
                    tool,
                    "stalled_cursor",
                    None,
                    page,
                    &items,
                    &next_cursor,
                ));
            }
            seen_cursors.insert(next_cursor.clone());
            cursor = next_cursor.clone();
            if page == page_limit {
                truncated = true;
                stop_reason = "max_pages".into();
                complete = false;
                has_more = true;
                break;
            }
            page += 1;
        }
        let mut out = Map::new();
        out.insert("contractVersion".into(), json!("doc.list.v1"));
        out.insert("status".into(), json!("success"));
        out.insert("count".into(), json!(items.len()));
        out.insert(output_key.into(), Value::Array(items));
        out.insert("pagesRead".into(), json!(pages_read));
        out.insert("complete".into(), json!(complete));
        out.insert("truncated".into(), json!(truncated));
        out.insert("hasMore".into(), json!(has_more));
        out.insert("nextCursor".into(), json!(next_cursor));
        out.insert("stopReason".into(), json!(stop_reason));
        out.insert("failures".into(), json!([]));
        Ok(Value::Object(out))
    }

    /// dws `readShortcutContent`：字面量，或 `@工作目录相对路径`；统一换行符。
    fn doc_read_content(&self, raw: &str, flag: &str) -> DtResult<String> {
        let input = raw.trim();
        if input == "-" {
            return Err(verr(format!(
                "--{flag} -（stdin）在库调用中不可用；请直接传内容，或传 @工作目录相对路径"
            )));
        }
        let Some(path) = input.strip_prefix('@') else {
            return Ok(normalize_line_endings(raw));
        };
        let path = path.trim();
        if path.is_empty() || std::path::Path::new(path).is_absolute() {
            return Err(verr(format!(
                "--{flag} 的 @file 只接受工作目录内的相对路径；请先暂存到工作目录后传 @相对路径"
            )));
        }
        let abs = files::safe_input_path(&self.options().cwd, path)
            .map_err(|e| verr(format!("--{flag} 的 @file 不能逃逸工作目录：{}", e.message)))?;
        let data = std::fs::read(&abs)
            .map_err(|e| verr(format!("--{flag}: 读取文件 {path:?} 失败: {e}")))?;
        Ok(normalize_line_endings(&String::from_utf8_lossy(&data)))
    }

    /// dws `validateWorkspaceInputPath`：工作目录内已存在文件的相对路径，返回绝对路径。
    fn doc_input_file(&self, raw: &str, flag: &str) -> DtResult<std::path::PathBuf> {
        let p = raw.trim();
        if p.is_empty() || std::path::Path::new(p).is_absolute() {
            return Err(verr(format!(
                "--{flag} 只接受工作目录内已暂存文件的相对路径"
            )));
        }
        let abs = files::safe_input_path(&self.options().cwd, p).map_err(|e| {
            verr(format!(
                "--{flag} 不能逃逸工作目录；请先把文件暂存到工作目录（{}）",
                e.message
            ))
        })?;
        if !abs.exists() {
            return Err(verr(format!("--{flag}: 读取文件 {p:?} 失败: 文件不存在")));
        }
        Ok(abs)
    }

    /// dws `readDocVerification`：有界重试读回，直到 `verify` 通过或用尽重试。
    async fn doc_read_verification<F>(
        &self,
        tool: &str,
        params: Value,
        all_blocks: bool,
        verify: F,
    ) -> DtResult<Value>
    where
        F: Fn(&Value) -> bool,
    {
        let mut last: Option<Value> = None;
        let mut last_err: Option<DtError> = None;
        let waits = VERIFY_DELAYS_MS.iter().map(|ms| Some(*ms)).chain([None]);
        for wait in waits {
            let r = if all_blocks && tool == "list_document_blocks" {
                self.doc_read_all_blocks(params.clone()).await
            } else {
                self.doc_rcall(P, tool, params.clone()).await
            };
            match r {
                Ok(d) => {
                    last_err = None;
                    if verify(&d) {
                        return Ok(d);
                    }
                    last = Some(d);
                }
                Err(e) => last_err = Some(e),
            }
            if let Some(ms) = wait {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }
        if let Some(e) = last_err {
            return Err(e);
        }
        Ok(last.unwrap_or(Value::Null))
    }

    /// dws `readAllDocumentBlocks`：按 startIndex/endIndex 读完全部块。
    async fn doc_read_all_blocks(&self, base: Value) -> DtResult<Value> {
        let mut all: Vec<Value> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut start = 0;
        while start < BLOCK_MAX {
            let mut params = base.clone();
            params["startIndex"] = json!(start);
            params["endIndex"] = json!(start + BLOCK_PAGE - 1);
            let page = self.doc_rcall(P, "list_document_blocks", params).await?;
            let blocks = document_block_entries(&page)
                .ok_or_else(|| DtError::api("list_document_blocks 回读缺少 blocks 数组"))?;
            let ident = block_page_identity(&blocks);
            if !ident.is_empty() && !seen.insert(ident) {
                return Err(DtError::api(
                    "list_document_blocks 分页停滞，无法证明回读完整",
                ));
            }
            let n = blocks.len() as i64;
            all.extend(blocks);
            let (has, known, _) = page_state(&page);
            if known && !has {
                let total = all.len();
                return Ok(json!({ "blocks": all, "hasMore": false, "totalCount": total }));
            }
            if !known {
                if let Some(total) = nested_non_negative_int(&page, &["totalCount", "total_count"])
                {
                    if all.len() as i64 >= total {
                        return Ok(json!({ "blocks": all, "hasMore": false, "totalCount": total }));
                    }
                }
                if n < BLOCK_PAGE {
                    let total = all.len();
                    return Ok(json!({ "blocks": all, "hasMore": false, "totalCount": total }));
                }
            }
            if n == 0 {
                return Err(DtError::api(
                    "list_document_blocks 声明仍有下一页但当前页为空，无法证明回读完整",
                ));
            }
            start += BLOCK_PAGE;
        }
        Err(DtError::api(format!(
            "list_document_blocks 超过 {BLOCK_MAX} 个块，无法在安全上限内完成回读"
        )))
    }

    /// 统一下载：把 `url` 安全下载到 `base_dir` 下的 `output`（默认 no-clobber），返回 (相对路径, 字节数, 绝对路径)。
    async fn doc_download(
        &self,
        data: &Value,
        base_dir: &std::path::Path,
        output: &str,
        overwrite: bool,
    ) -> DtResult<(String, u64, std::path::PathBuf)> {
        let url = nested_string_deep(data, &["downloadUrl", "resourceUrl", "imageUrl", "url"]);
        if url.is_empty() {
            return Err(DtError::api("附件下载响应缺少 downloadUrl/resourceUrl"));
        }
        let parsed = url::Url::parse(&url).map_err(|_| DtError::api("下载地址无效"))?;
        if parsed.scheme() != "https"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(DtError::api("下载地址必须是不含凭据的 https"));
        }
        let headers = nested_map(data)
            .get("headers")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let preferred = nested_string_deep(data, &["fileName", "name"]);
        let info = files::DownloadInfo {
            url: url.clone(),
            headers,
            preferred_name: preferred.clone(),
        };
        let dest = files::resolve_output_path(base_dir, output, &url, overwrite, &preferred)?;
        let n = files::download_atomically(&info, &dest, overwrite).await?;
        Ok((files::rel_path(base_dir, &dest), n, dest))
    }
}

fn normalize_line_endings(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn nested_non_negative_int(v: &Value, keys: &[&str]) -> Option<i64> {
    let m = v.as_object()?;
    for k in keys {
        if let Some(n) = m.get(*k).and_then(json_int) {
            if n >= 0 {
                return Some(n);
            }
        }
    }
    ["result", "data"]
        .iter()
        .find_map(|w| m.get(*w).and_then(|x| nested_non_negative_int(x, keys)))
}

/* ------------------------------------------------------------------ */
/* 块结构工具（JSONML / element）                                       */
/* ------------------------------------------------------------------ */

/// dws `jsonMLBlockIdentity`：`[tag, {uuid|blockId|elementId|id}, ...]`。
fn jsonml_identity(el: &[Value]) -> String {
    if el.len() < 2 {
        return String::new();
    }
    match (&el[0], &el[1]) {
        (Value::String(tag), Value::Object(_)) if !tag.trim().is_empty() => {
            nested_string(&el[1], &["uuid", "blockId", "elementId", "id"])
        }
        _ => String::new(),
    }
}

fn is_jsonml_payload_key(k: &str) -> bool {
    let n = k.replace(['_', '-'], "").to_lowercase();
    n == "jsonml" || n == "content"
}

/// dws `orderedJSONMLBlocks`：先序收集所有带身份的 JSONML 元素（会解开字符串化的 jsonml/content）。
fn ordered_jsonml_blocks(v: &Value) -> Vec<Vec<Value>> {
    fn walk(v: &Value, out: &mut Vec<Vec<Value>>) {
        match v {
            Value::Object(m) => {
                for (k, c) in m {
                    if let (Some(s), true) = (c.as_str(), is_jsonml_payload_key(k)) {
                        if let Ok(d) = serde_json::from_str::<Value>(s) {
                            walk(&d, out);
                        }
                        continue;
                    }
                    walk(c, out);
                }
            }
            Value::Array(a) => {
                if !jsonml_identity(a).is_empty() {
                    out.push(a.clone());
                }
                let start = usize::from(a.first().is_some_and(Value::is_string));
                for c in a.iter().skip(start) {
                    walk(c, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

/// dws `orderedDocumentBlocks`：element 格式的块（`element` 包装或自身带身份）。
fn ordered_document_blocks(v: &Value) -> Vec<Value> {
    fn walk(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Object(m) => {
                if let Some(el) = m.get("element").and_then(Value::as_object) {
                    if !block_identity(el, "").is_empty() {
                        out.push(Value::Object(el.clone()));
                        return;
                    }
                }
                if !block_identity(m, "").is_empty() {
                    out.push(v.clone());
                    return;
                }
                for c in m.values() {
                    walk(c, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

fn ordered_canonical_blocks(v: &Value, format: &str) -> Vec<Value> {
    if format == "jsonml" {
        ordered_jsonml_blocks(v)
            .into_iter()
            .map(Value::Array)
            .collect()
    } else {
        ordered_document_blocks(v)
    }
}

fn canonical_identity(v: &Value, format: &str) -> String {
    if format == "jsonml" {
        return v.as_array().map(|a| jsonml_identity(a)).unwrap_or_default();
    }
    v.as_object()
        .map(|m| block_identity(m, ""))
        .unwrap_or_default()
}

/// dws `findBlock`：任意深度身份匹配的对象。
fn find_block(v: &Value, target: &str) -> Option<Value> {
    match v {
        Value::Object(m) => {
            if block_identity(m, "") == target {
                return Some(v.clone());
            }
            m.values().find_map(|c| find_block(c, target))
        }
        Value::Array(a) => a.iter().find_map(|c| find_block(c, target)),
        _ => None,
    }
}

fn find_canonical_block(v: &Value, target: &str, format: &str) -> Option<Value> {
    if format == "jsonml" {
        return ordered_jsonml_blocks(v)
            .into_iter()
            .find(|b| jsonml_identity(b) == target)
            .map(Value::Array);
    }
    find_block(v, target)
}

/// dws `canonicalBlockContent`。
fn canonical_block_content(v: &Value, format: &str) -> String {
    let v = v
        .as_object()
        .and_then(|m| m.get("element"))
        .filter(|e| e.is_object())
        .unwrap_or(v);
    if format == "jsonml" {
        if let Some(s) = v.get("jsonml").and_then(Value::as_str) {
            return normalize_jsonml(s);
        }
        if let Some(s) = v.as_str() {
            return normalize_jsonml(s);
        }
        return normalize_jsonml(&v.to_string());
    }
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if let Some(s) = m.get("text").and_then(Value::as_str) {
                    out.push(s.to_string());
                    return;
                }
                for (k, c) in m {
                    if matches!(k.as_str(), "id" | "blockId" | "uuid" | "blockType") {
                        continue;
                    }
                    walk(c, out);
                }
            }
            Value::Array(a) => {
                let start = usize::from(a.first().is_some_and(Value::is_string));
                a.iter().skip(start).for_each(|c| walk(c, out));
            }
            Value::String(s) => out.push(s.clone()),
            _ => {}
        }
    }
    let mut texts = Vec::new();
    walk(v, &mut texts);
    normalize_markdown(&texts.join("\n"))
}

fn canonical_heading_level(v: &Value) -> i64 {
    let Some(mut m) = v.as_object() else { return 0 };
    if let Some(el) = m.get("element").and_then(Value::as_object) {
        m = el;
    }
    if let Some(bt) = m.get("blockType").and_then(Value::as_str) {
        if !bt.is_empty() && bt != "heading" {
            return 0;
        }
    }
    let Some(h) = m.get("heading").and_then(Value::as_object) else {
        return 0;
    };
    match h.get("level") {
        Some(Value::Number(n)) => json_int(&Value::Number(n.clone())).unwrap_or(0),
        Some(Value::String(s)) => s.trim().trim_start_matches("heading-").parse().unwrap_or(0),
        _ => 0,
    }
}

fn block_content_equals(data: &Value, block_id: &str, expected: &str, format: &str) -> bool {
    match find_canonical_block(data, block_id, format) {
        Some(b) => canonical_block_content(&b, format) == normalize_content(expected, format),
        None => false,
    }
}

/// dws `verifyInsertedCanonicalBlock`：新块必须紧挨参考块（before/after）且内容一致。
fn verify_inserted_block(
    result: &Value,
    data: &Value,
    reference: &str,
    where_: &str,
    expected: &str,
    format: &str,
    heading_level: i64,
) -> bool {
    let expected = normalize_content(expected, format);
    let blocks = ordered_canonical_blocks(data, format);
    for (i, b) in blocks.iter().enumerate() {
        if canonical_identity(b, format) != reference {
            continue;
        }
        let idx = if where_ == "before" {
            i as i64 - 1
        } else {
            i as i64 + 1
        };
        if idx < 0 || idx as usize >= blocks.len() {
            return false;
        }
        let inserted = &blocks[idx as usize];
        let inserted_id = nested_string(result, &["blockId", "elementId", "id"]);
        if !inserted_id.is_empty() && canonical_identity(inserted, format) != inserted_id {
            return false;
        }
        if canonical_block_content(inserted, format) != expected {
            return false;
        }
        return heading_level == 0 || canonical_heading_level(inserted) == heading_level;
    }
    false
}

/// dws `documentBlockEntries`。
fn document_block_entries(v: &Value) -> Option<Vec<Value>> {
    let m = v.as_object()?;
    for k in ["blocks", "items"] {
        if let Some(a) = m.get(k).and_then(Value::as_array) {
            return Some(a.clone());
        }
    }
    if let Some(s) = m.get("jsonml").and_then(Value::as_str) {
        if let Ok(d) = serde_json::from_str::<Value>(s) {
            return Some(
                ordered_jsonml_blocks(&d)
                    .into_iter()
                    .map(Value::Array)
                    .collect(),
            );
        }
    }
    ["result", "data"]
        .iter()
        .find_map(|w| m.get(*w).and_then(document_block_entries))
}

fn block_page_identity(blocks: &[Value]) -> String {
    if blocks.is_empty() {
        return String::new();
    }
    let mut ids = Vec::new();
    for b in blocks {
        let id = match b {
            Value::Object(m) => {
                let mut id = block_identity(m, "");
                if id.is_empty() {
                    if let Some(el) = m.get("element").and_then(Value::as_object) {
                        id = block_identity(el, "");
                    }
                }
                id
            }
            Value::Array(a) => jsonml_identity(a),
            _ => String::new(),
        };
        if id.is_empty() {
            return String::new();
        }
        ids.push(id);
    }
    json!(ids).to_string()
}

/// dws `documentTopBlocks`：完整 JSONML root 的顶层块（必须有唯一 ID）。
fn document_top_blocks(data: &Value) -> DtResult<Vec<Value>> {
    let raw = nested_string(data, &["jsonml"]);
    if raw.is_empty() {
        return Err(DtError::api(
            "读取缺少完整JSONML，不能进行本地章节/块范围计算",
        ));
    }
    let root: Vec<Value> = serde_json::from_str(&raw)
        .ok()
        .filter(|r: &Vec<Value>| r.len() >= 2 && r[0] == json!("root"))
        .ok_or_else(|| DtError::api("需要完整JSONML root，不能把fragment或未知结构当成全文"))?;
    let mut seen = std::collections::HashSet::new();
    for v in &root[2..] {
        let b = v
            .as_array()
            .filter(|b| b.len() >= 2)
            .ok_or_else(|| DtError::api("文档顶层块结构无效"))?;
        let id = jsonml_identity(b);
        if id.is_empty() || !seen.insert(id) {
            return Err(DtError::api("文档顶层块缺少唯一ID"));
        }
    }
    Ok(root[2..].to_vec())
}

/// dws `jsonMLPlainText`。
fn jsonml_plain_text(v: &Value) -> String {
    fn walk(v: &Value, out: &mut String) {
        match v {
            Value::String(s) => out.push_str(s),
            Value::Array(a) if a.len() > 2 => a[2..].iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    let mut s = String::new();
    walk(v, &mut s);
    s
}

/* ------------------------------------------------------------------ */
/* 回读内容比较                                                         */
/* ------------------------------------------------------------------ */

fn normalize_content(raw: &str, format: &str) -> String {
    if format == "jsonml" {
        normalize_jsonml(raw)
    } else {
        normalize_markdown(raw)
    }
}

/// dws `normalizeMarkdownForVerification`。
fn normalize_markdown(raw: &str) -> String {
    let raw = normalize_line_endings(raw);
    let mut lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in raw.split('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            lines.push(trimmed.to_string());
            continue;
        }
        if in_fence {
            lines.push(line.trim_end_matches([' ', '\t']).to_string());
            continue;
        }
        if trimmed.is_empty() {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        let l = if trimmed.contains('|') {
            trimmed
                .split('|')
                .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect::<Vec<_>>()
                .join("|")
        } else {
            trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        lines.push(l);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// dws `normalizeJSONMLForVerification`：去掉身份字段、服务端默认属性和自动生成的 text span。
fn normalize_jsonml(raw: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return normalize_markdown(raw);
    };
    fn defaults(tag: &str) -> Vec<(&'static str, Value)> {
        match tag {
            "hr" => vec![("sz", json!(1))],
            "tc" => vec![
                ("colspan", json!(1)),
                ("rowspan", json!(1)),
                ("valign", json!("middle")),
            ],
            "code" => vec![
                ("code", json!("")),
                ("syntax", json!("plaintext")),
                ("theme", json!("default")),
                ("wrap", json!(true)),
                ("showlinenumber", json!(true)),
                ("fold", json!(false)),
            ],
            _ => vec![],
        }
    }
    fn num_eq(a: &Value, b: &Value) -> bool {
        match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        }
    }
    fn norm(v: &Value) -> Value {
        match v {
            Value::Array(a) => {
                if a.is_empty() {
                    return json!([]);
                }
                let Some(tag) = a[0].as_str() else {
                    return Value::Array(a.iter().map(norm).collect());
                };
                let mut start = 1;
                let mut attrs = Map::new();
                if let Some(Value::Object(_)) = a.get(1) {
                    if let Value::Object(m) = norm(&a[1]) {
                        attrs = m;
                    }
                    let d = defaults(&tag.to_lowercase());
                    attrs.retain(|k, v| {
                        if v.as_object().is_some_and(Map::is_empty) {
                            return false;
                        }
                        !d.iter().any(|(dk, dv)| dk == k && num_eq(v, dv))
                    });
                    if tag.eq_ignore_ascii_case("root") {
                        attrs.retain(|k, _| k != "sectpr");
                    }
                    start = 2;
                }
                let children: Vec<Value> = a[start..]
                    .iter()
                    .map(norm)
                    .filter(|c| !c.is_null() && !is_empty_text(c))
                    .collect();
                if tag.eq_ignore_ascii_case("span") && generated_span(&attrs) {
                    if children.len() == 1 {
                        return children.into_iter().next().unwrap();
                    }
                    return Value::Array(children);
                }
                let mut out = vec![json!(tag.to_lowercase()), Value::Object(attrs)];
                out.extend(children);
                Value::Array(out)
            }
            Value::Object(m) => {
                let mut out = Map::new();
                for (k, c) in m {
                    let nk = k.replace(['_', '-'], "").to_lowercase();
                    if matches!(nk.as_str(), "uuid" | "blockid" | "elementid" | "index") {
                        continue;
                    }
                    out.insert(nk, norm(c));
                }
                Value::Object(out)
            }
            Value::String(s) => json!(normalize_line_endings(s)),
            other => other.clone(),
        }
    }
    fn is_empty_text(v: &Value) -> bool {
        match v {
            Value::String(s) => s.is_empty(),
            Value::Array(a) => a.is_empty(),
            _ => false,
        }
    }
    fn generated_span(attrs: &Map<String, Value>) -> bool {
        if attrs.is_empty() {
            return true;
        }
        attrs.len() == 1
            && attrs
                .get("datatype")
                .and_then(Value::as_str)
                .is_some_and(|s| s == "text" || s == "leaf")
    }
    sort_keys(&norm(&v)).to_string()
}

/// 递归按键排序（Go map 序列化是有序的；本 crate 开了 preserve_order）。
fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sort_keys(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

/// dws `documentContentCandidates`：回读里可能承载正文的字符串。
fn content_candidates(v: &Value, format: &str) -> Vec<String> {
    let wanted: &[&str] = if format == "jsonml" {
        &["content", "jsonml"]
    } else {
        &["content", "markdown"]
    };
    fn walk(v: &Value, root: bool, wanted: &[&str], out: &mut Vec<String>) {
        match v {
            Value::String(s) if root => out.push(s.clone()),
            Value::Object(m) => {
                for (k, c) in m {
                    let nk = k.replace(['_', '-'], "").to_lowercase();
                    if let Some(s) = c.as_str() {
                        if wanted.contains(&nk.as_str()) {
                            out.push(s.to_string());
                        }
                    }
                    walk(c, false, wanted, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, false, wanted, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, true, wanted, &mut out);
    out
}

/// dws `stripReadbackDocumentTitle`：去掉回读首行的一级标题（服务端可能把文档名写成首行）。
fn strip_readback_title(content: &str) -> String {
    let mut lines: Vec<&str> = content.split('\n').collect();
    if lines
        .first()
        .is_some_and(|l| l.trim_start().starts_with("# "))
    {
        lines.remove(0);
        while lines.first().is_some_and(|l| l.trim().is_empty()) {
            lines.remove(0);
        }
        return lines.join("\n");
    }
    content.to_string()
}

/// Markdown 结构指纹（pulldown-cmark）：块类型 + 规整后的文本 + 链接目标；
/// 忽略列表符号、强调符号写法、空白差异；@人链接目标统一成 mention。
fn markdown_fingerprint(src: &str) -> Vec<String> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let mut out = Vec::new();
    let mut text = String::new();
    let flush = |text: &mut String, out: &mut Vec<String>| {
        let s = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !s.is_empty() {
            out.push(format!("t:{s}"));
        }
        text.clear();
    };
    for ev in Parser::new_ext(src, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Start(tag) => {
                flush(&mut text, &mut out);
                let k = match tag {
                    Tag::Paragraph => "p".to_string(),
                    Tag::Heading { level, .. } => format!("h{}", level as u8),
                    Tag::BlockQuote(_) => "quote".into(),
                    Tag::CodeBlock(_) => "code".into(),
                    Tag::List(Some(_)) => "ol".into(),
                    Tag::List(None) => "ul".into(),
                    Tag::Item => "li".into(),
                    Tag::Table(_) => "table".into(),
                    Tag::TableHead => "thead".into(),
                    Tag::TableRow => "tr".into(),
                    Tag::TableCell => "td".into(),
                    Tag::Link { dest_url, .. } => {
                        let d = dest_url.to_string();
                        if d.starts_with("alidocs-mcp://doc/mention")
                            || d.starts_with("dingtalk://dingtalkclient/page/profile")
                        {
                            "a:mention".into()
                        } else {
                            format!("a:{d}")
                        }
                    }
                    Tag::Image { dest_url, .. } => format!("img:{dest_url}"),
                    _ => continue,
                };
                out.push(k);
            }
            Event::End(end) => {
                if !matches!(
                    end,
                    TagEnd::Emphasis
                        | TagEnd::Strong
                        | TagEnd::Strikethrough
                        | TagEnd::Link
                        | TagEnd::Image
                ) {
                    flush(&mut text, &mut out);
                }
            }
            Event::Text(s) | Event::Code(s) => text.push_str(&s),
            Event::SoftBreak | Event::HardBreak => text.push(' '),
            Event::Rule => {
                flush(&mut text, &mut out);
                out.push("hr".into());
            }
            Event::Html(s) | Event::InlineHtml(s) => text.push_str(&s),
            _ => {}
        }
    }
    flush(&mut text, &mut out);
    out
}

/// dws `verifyUpdatedDocumentContent`：overwrite 要求全文一致，append 要求以预期内容结尾。
fn verify_updated_content(v: &Value, expected: &str, mode: &str, format: &str) -> bool {
    let exp = normalize_content(expected, format);
    let exp_fp = (format == "markdown").then(|| markdown_fingerprint(expected));
    for cand in content_candidates(v, format) {
        let actual = normalize_content(&cand, format);
        if mode == "overwrite" {
            if actual == exp || (format == "markdown" && strip_readback_title(&actual) == exp) {
                return true;
            }
            if let Some(fp) = &exp_fp {
                if &markdown_fingerprint(&cand) == fp
                    || &markdown_fingerprint(&strip_readback_title(&cand)) == fp
                {
                    return true;
                }
            }
            continue;
        }
        if actual == exp || actual.ends_with(&format!("\n{exp}")) {
            return true;
        }
        if let Some(fp) = &exp_fp {
            let a = markdown_fingerprint(&cand);
            if !fp.is_empty() && a.len() >= fp.len() && a[a.len() - fp.len()..] == fp[..] {
                return true;
            }
        }
    }
    false
}

/// 回读摘要（dws `compactDocVerification` 的精简版：不重复整篇正文）。
fn compact_verification(v: &Value, expected: &str, mode: &str, format: &str) -> Value {
    let mut s = json!({ "verified": true });
    if !expected.is_empty() {
        s["kind"] = json!("content");
        s["mode"] = json!(mode);
        s["format"] = json!(format);
        s["expectedBytes"] = json!(expected.len());
        let runes: Vec<char> = expected.chars().collect();
        let excerpt: String = if runes.len() <= 160 {
            expected.to_string()
        } else if mode == "append" {
            format!("…{}", runes[runes.len() - 160..].iter().collect::<String>())
        } else {
            format!(
                "{}…{}",
                runes[..80].iter().collect::<String>(),
                runes[runes.len() - 80..].iter().collect::<String>()
            )
        };
        s["excerpt"] = json!(excerpt);
    } else {
        s["kind"] = json!("readback");
        if let Some(n) = document_block_entries(v) {
            s["blockCount"] = json!(n.len());
        }
    }
    s
}

/* ------------------------------------------------------------------ */
/* JSONML 输入校验                                                      */
/* ------------------------------------------------------------------ */

/// dws `validateJSONMLElement`：顶层必须是单个 `[tag, ...]` 元素。
fn validate_jsonml_element(raw: &str) -> DtResult<Value> {
    let v: Value = serde_json::from_str(raw).map_err(|e| verr(format!("JSONML 解析失败: {e}")))?;
    let root = v.as_array().ok_or_else(|| verr("JSONML 顶层必须是数组"))?;
    if root.is_empty() {
        return Err(verr("JSONML 顶层数组不能为空"));
    }
    if root[0].is_array() {
        return Err(verr(
            "JSONML 顶层必须是单个元素，不能使用元素数组包裹；请传 [\"root\", {...}, ...] 或单个 block 元素",
        ));
    }
    if !root[0].as_str().is_some_and(|s| !s.trim().is_empty()) {
        return Err(verr("JSONML 第一个元素必须是非空标签名"));
    }
    Ok(v)
}

/// 结构校验：每个元素是 `[非空标签, {属性}?, 子节点...]`，子节点是字符串或元素。
fn check_jsonml_tree(v: &Value) -> DtResult<()> {
    match v {
        Value::String(_) => Ok(()),
        Value::Array(a) => {
            let tag = a.first().and_then(Value::as_str).unwrap_or_default();
            if tag.trim().is_empty() {
                return Err(verr("JSONML 标签必须是非空字符串"));
            }
            let start = if a.get(1).is_some_and(Value::is_object) {
                2
            } else {
                1
            };
            a[start..].iter().try_for_each(check_jsonml_tree)
        }
        _ => Err(verr("JSONML 子元素必须是文本或元素数组")),
    }
}

/// dws `PrepareDocJSONMLBody`：整篇正文，必须以 root 为根。返回紧凑 JSON。
fn prepare_jsonml_body(raw: &str) -> DtResult<String> {
    let v: Value = serde_json::from_str(raw)
        .map_err(|e| verr(format!("--doc-format jsonml 内容不是合法 JSON: {e}")))?;
    let a = v.as_array().ok_or_else(|| verr("JSONML 顶层必须是数组"))?;
    if a.is_empty() {
        return Err(verr(
            "--doc-format jsonml body 为空数组，期望 [\"root\", {attrs?}, ...blocks]",
        ));
    }
    if a[0].as_str() != Some("root") {
        return Err(verr(format!(
            "--doc-format jsonml body 必须以 \"root\" 为根节点，格式: [\"root\", {{attrs?}}, ...blocks]。当前首元素: {}",
            a[0]
        )));
    }
    check_jsonml_tree(&v)?;
    let s = v.to_string();
    validate_jsonml_element(&s)?;
    Ok(s)
}

/// dws `PrepareDocJSONMLBlockInput`：单个块，或块序列 `[[...],[...]]`（返回 sequence=true）。
fn prepare_jsonml_block_input(raw: &str) -> DtResult<(String, bool)> {
    if raw.trim().is_empty() {
        return Err(verr(
            "--doc-format jsonml 要求通过 --content 提供 JSONML 数组",
        ));
    }
    let mut v: Value = serde_json::from_str(raw)
        .map_err(|e| verr(format!("--doc-format jsonml 内容不是合法 JSON: {e}")))?;
    if let Some(inner) = v.get("jsonml").cloned() {
        v = inner;
    }
    let a = v.as_array().ok_or_else(|| verr("JSONML 顶层必须是数组"))?;
    if a.is_empty() {
        return Err(verr("JSONML 顶层数组不能为空"));
    }
    if a[0].is_array() {
        a.iter().try_for_each(check_jsonml_tree)?;
        return Ok((v.to_string(), true));
    }
    check_jsonml_tree(&v)?;
    Ok((v.to_string(), false))
}

/* ------------------------------------------------------------------ */
/* Markdown 分片                                                        */
/* ------------------------------------------------------------------ */

/// 长 Markdown 分片（近似 dws `SplitMarkdownForAppend`）：在围栏外的空行处切分，每片 ≤ `limit` 字符；
/// 单个块超长时按行硬切。返回 (分片, 是否有硬切降级)。
fn split_markdown(content: &str, limit: usize) -> (Vec<String>, bool) {
    if limit == 0 || content.chars().count() <= limit {
        return (vec![content.to_string()], false);
    }
    // 按块（空行分隔，围栏内不分）切开
    let mut blocks: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_fence = false;
    for line in content.split('\n') {
        let tr = line.trim();
        if tr.starts_with("```") || tr.starts_with("~~~") {
            in_fence = !in_fence;
        }
        if !in_fence && tr.is_empty() {
            if !cur.is_empty() {
                blocks.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(line);
    }
    if !cur.is_empty() {
        blocks.push(cur);
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut acc = String::new();
    let mut degraded = false;
    let push_piece = |acc: &mut String, chunks: &mut Vec<String>, piece: &str| {
        let need = acc.chars().count() + piece.chars().count() + 2;
        if !acc.is_empty() && need > limit {
            chunks.push(std::mem::take(acc));
        }
        if !acc.is_empty() {
            acc.push_str("\n\n");
        }
        acc.push_str(piece);
    };
    for b in blocks {
        if b.chars().count() <= limit {
            push_piece(&mut acc, &mut chunks, &b);
            continue;
        }
        degraded = true;
        let mut part = String::new();
        for line in b.split('\n') {
            let mut line = line.to_string();
            while line.chars().count() > limit {
                let head: String = line.chars().take(limit).collect();
                line = line.chars().skip(limit).collect();
                if !part.is_empty() {
                    push_piece(&mut acc, &mut chunks, &std::mem::take(&mut part));
                }
                push_piece(&mut acc, &mut chunks, &head);
            }
            if part.chars().count() + line.chars().count() + 1 > limit && !part.is_empty() {
                push_piece(&mut acc, &mut chunks, &std::mem::take(&mut part));
            }
            if !part.is_empty() {
                part.push('\n');
            }
            part.push_str(&line);
        }
        if !part.is_empty() {
            push_piece(&mut acc, &mut chunks, &part);
        }
    }
    if !acc.is_empty() {
        chunks.push(acc);
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    (chunks, degraded)
}

fn chunk_summary(chunks: &[String], degraded: bool) -> Value {
    json!({
        "chunks": chunks.len(),
        "limitRunes": CHUNK_RUNES,
        "chunkRunes": chunks.iter().map(|c| c.chars().count()).collect::<Vec<_>>(),
        "degraded": degraded,
    })
}

/// dws `StripDuplicateTitle`：正文首个非空行是与文档名相同的一级标题时去掉它。
fn strip_duplicate_title(markdown: &str, name: &str) -> String {
    let mut rest = markdown;
    loop {
        let (line, tail, has_nl) = match rest.split_once('\n') {
            Some((l, r)) => (l, r, true),
            None => (rest, "", false),
        };
        if !line.trim_matches([' ', '\t', '\r']).is_empty() {
            break;
        }
        if !has_nl {
            return markdown.to_string();
        }
        rest = tail;
    }
    let heading = rest.trim_start_matches(' ');
    if rest.len() - heading.len() > 3 || !heading.starts_with("# ") {
        return markdown.to_string();
    }
    let (head_raw, after) = match heading.find('\n') {
        Some(i) => (&heading[2..i], Some(&heading[i + 1..])),
        None => (&heading[2..], None),
    };
    // dws normalizeHeadingText：去掉结尾 ATX #、行内格式符号，小写比较
    let norm = |s: &str| {
        let mut s = s.trim().to_string();
        if let Some(i) = s.rfind(' ') {
            let suffix = &s[i + 1..];
            if !suffix.is_empty() && suffix.trim_matches('#').is_empty() {
                s = s[..i].trim().to_string();
            }
        }
        for m in ["**", "__", "~~", "*", "_", "`"] {
            s = s.replace(m, "");
        }
        s.trim().to_lowercase()
    };
    if norm(head_raw) != norm(name) {
        return markdown.to_string();
    }
    match after {
        None => String::new(),
        Some(a) => a.trim_start_matches('\n').to_string(),
    }
}

/// dws `docDefaultTitle`：Markdown 首个一级标题（≤80 字符），否则“未命名文档”。
fn default_title(content: &str, format: &str) -> String {
    use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
    if format == "markdown" {
        let mut in_h1 = false;
        let mut title = String::new();
        for ev in Parser::new(content) {
            match ev {
                Event::Start(Tag::Heading {
                    level: HeadingLevel::H1,
                    ..
                }) => {
                    in_h1 = true;
                    title.clear();
                }
                Event::End(TagEnd::Heading(HeadingLevel::H1)) => {
                    in_h1 = false;
                    let tt = title.trim();
                    if !tt.is_empty() {
                        return tt.chars().take(80).collect();
                    }
                }
                Event::Text(s) | Event::Code(s) if in_h1 => title.push_str(&s),
                _ => {}
            }
        }
    }
    "未命名文档".into()
}

/// dws `inferMimeType`。
fn infer_mime(name: &str) -> &'static str {
    let ext = std::path::Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "json" => "application/json",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "txt" => "text/plain",
        "html" => "text/html",
        "md" => "text/markdown",
        _ => "application/octet-stream",
    }
}

/// dws `validateDocResourceID`：resourceId 必须是 UUID。
fn validate_resource_id(raw: &str) -> DtResult<String> {
    let s = raw.trim();
    if uuid::Uuid::parse_str(s).is_err() {
        return Err(verr(
            "--resource-id 应为 UUID 格式（来自 +media-list 返回的 resourceId 字段），不要从 OSS/URL 链接中提取；请先执行 doc().list_media 获取",
        ));
    }
    Ok(s.to_string())
}

/// dws `normalizeMentionUserIDs`：逗号列表或单个 JSON 数组字符串。
fn normalize_mentions(values: &[String]) -> DtResult<Vec<String>> {
    let mut vals: Vec<String> = values.to_vec();
    if vals.len() == 1 && vals[0].trim().starts_with('[') {
        let d: Vec<Value> = serde_json::from_str(&vals[0])
            .map_err(|e| verr(format!("--mention JSON 数组解析失败: {e}")))?;
        vals = d
            .into_iter()
            .map(|x| match x {
                Value::String(s) => Ok(s),
                Value::Number(n) => Ok(n.to_string()),
                _ => Err(verr("--mention JSON 数组只接受字符串或数字 uid")),
            })
            .collect::<DtResult<_>>()?;
    }
    let out = non_empty_list(&vals);
    if out.is_empty() {
        return Err(verr("--mention 至少包含一个非空用户 uid"));
    }
    Ok(out)
}
