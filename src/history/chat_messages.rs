//! `chat +chat-messages`：读会话消息（dws `smart/chat_messages.go`）。

use crate::types::SortOrder;
use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use super::{failure, finish, ledger, page_delay, DownloadTo, PageLedger};
use crate::bot::{ApiResult, Client, Target};
use crate::dingtalk::chat::{self, ResolvedTarget};
use crate::dingtalk::chatmsg::{
    self, cursor_ms, ms_to_rfc3339, project_message, stable_message_id,
};
use crate::dingtalk::{resolver, DtError, DtResult};

const TOOL: &str = "chat/chat-messages";
const DEFAULT_PAGE_LIMIT: usize = 50;
const HARD_PAGE_LIMIT: usize = 500;
const ALL_PAGE_SIZE: u64 = 100;

/// `get_messages` 选项（对应 `chat +chat-messages`）。
#[derive(Debug, Clone, Default)]
pub struct GetMessagesOptions {
    /// 开始时间（含）：RFC3339 / `YYYY-MM-DD HH:mm:ss` / `YYYY-MM-DD`（东八区）
    pub start: Option<String>,
    /// 结束时间（不含）
    pub end: Option<String>,
    /// 排序，默认 `Desc`。`Asc` 且没给 start 时，群聊自动从建群时间开始
    pub order: Option<SortOrder>,
    /// 每页条数（page_all 时默认 100）
    pub limit: Option<u32>,
    /// 自动翻页
    pub page_all: bool,
    /// 自动翻页页数上限，默认 50，最大 500
    pub page_limit: Option<u32>,
    /// 最多返回条数（仅 page_all）
    pub max_items: Option<u32>,
    /// 翻页间隔毫秒（仅 page_all）
    pub page_delay_ms: Option<u64>,
    /// 只保留这些发送人（userId / openDingTalkId / 姓名）
    pub sender: Vec<String>,
    /// 不补查 reaction
    pub no_reactions: bool,
    /// 补查话题回复（同时补查 reaction）
    pub with_threads: bool,
    pub download: DownloadTo,
}

struct Range {
    configured: bool,
    asc: bool,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
}

impl Range {
    /// 过滤一页：返回 (保留的行, 是否到达范围边界, 无法解析时间的消息 ID)。
    fn filter(&self, rows: Vec<Value>) -> (Vec<Value>, bool, Vec<String>) {
        if self.start.is_none() && self.end.is_none() {
            return (rows, false, vec![]);
        }
        let (s, e) = (
            self.start.map(|t| t.timestamp_millis()),
            self.end.map(|t| t.timestamp_millis()),
        );
        let mut out = Vec::new();
        let mut terminal = false;
        let mut bad = Vec::new();
        for r in rows {
            let Some(t) = chatmsg::create_time(&r).and_then(chatmsg::parse_time_ms) else {
                bad.push(stable_message_id(&r));
                continue;
            };
            if s.is_some_and(|s| t < s) {
                if !self.asc {
                    terminal = true;
                }
                continue;
            }
            if e.is_some_and(|e| t >= e) {
                if self.asc {
                    terminal = true;
                }
                continue;
            }
            out.push(r);
        }
        (out, terminal, bad)
    }

    fn metadata(&self) -> Value {
        let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        let mut m = Map::new();
        m.insert("order".into(), json!(if self.asc { "asc" } else { "desc" }));
        m.insert("semantics".into(), json!("[start,end)"));
        if let Some(s) = self.start {
            m.insert("startTime".into(), json!(s.with_timezone(&tz).to_rfc3339()));
        }
        if let Some(e) = self.end {
            m.insert("endTime".into(), json!(e.with_timezone(&tz).to_rfc3339()));
        }
        Value::Object(m)
    }
}

/// 群创建时间（`chat/get_conversation_info` 的 createAt）。
async fn group_created_at(bot: &Client, gid: &str) -> DtResult<DateTime<Utc>> {
    let data = bot
        .caller()
        .call(
            "chat",
            "get_conversation_info",
            json!({ "openConversationId": gid }),
        )
        .await?;
    let mut level = &data;
    for _ in 0..8 {
        if chatmsg::conversation_id(level)
            .map(chatmsg::scalar_string)
            .as_deref()
            == Some(gid)
        {
            if let Some(ms) = level
                .get("createAt")
                .and_then(chatmsg::parse_time_ms)
                .filter(|x| *x > 0)
            {
                return DateTime::from_timestamp_millis(ms)
                    .ok_or_else(|| DtError::validation("建群时间无效"));
            }
        }
        match level
            .get("result")
            .filter(|v| v.is_object())
            .or_else(|| level.get("conversationInfo").filter(|v| v.is_object()))
        {
            Some(n) => level = n,
            None => break,
        }
    }
    Err(DtError::validation("无法精确验证群创建时间，请提供 start"))
}

fn now_cst() -> String {
    chat::cn_time(Utc::now())
}

impl Client {
    /// 读会话消息（群：`chat/list_conversation_message_v2`；单聊：`chat/list_individual_chat_message`）。
    /// 支持时间范围、升降序、自动翻页、条数上限、发送人过滤、reaction / 话题补查、资源下载。
    pub async fn get_messages(&self, to: &Target, o: GetMessagesOptions) -> ApiResult {
        match self.get_messages_inner(to, o).await {
            Ok(r) => r,
            Err(e) => super::fail(e, TOOL),
        }
    }

    async fn get_messages_inner(&self, to: &Target, o: GetMessagesOptions) -> DtResult<ApiResult> {
        o.download.validate()?;
        let page_limit = o
            .page_limit
            .map(|x| x as usize)
            .unwrap_or(DEFAULT_PAGE_LIMIT);
        if !(1..=HARD_PAGE_LIMIT).contains(&page_limit) {
            return Err(DtError::validation("page_limit 必须在 1-500 之间"));
        }
        if !o.page_all
            && (o.max_items.is_some() || o.page_delay_ms.is_some() || o.page_limit.is_some())
        {
            return Err(DtError::validation(
                "page_limit / max_items / page_delay_ms 只能和 page_all 一起使用",
            ));
        }
        let target = chat::resolve_target(self.caller(), to).await?;
        let asc = match o.order.map(SortOrder::as_str) {
            None | Some("desc") => false,
            Some("asc") => true,
            Some(x) => {
                return Err(DtError::validation(format!(
                    "order 只能是 asc 或 desc，收到 {x}"
                )))
            }
        };
        let mut range = Range {
            configured: o.start.is_some() || o.end.is_some() || o.order.is_some(),
            asc,
            start: o.start.as_deref().map(chat::parse_user_time).transpose()?,
            end: o.end.as_deref().map(chat::parse_user_time).transpose()?,
        };
        if range.start.is_some() && range.end.is_none() {
            range.end = Some(Utc::now());
        }
        if let (Some(s), Some(e)) = (range.start, range.end) {
            if e <= s {
                return Err(DtError::validation("end 必须晚于 start"));
            }
        }
        if asc && range.start.is_none() {
            match &target {
                ResolvedTarget::Group(g) => {
                    range.start = Some(group_created_at(self, g).await?);
                    range.end.get_or_insert_with(Utc::now);
                }
                _ => return Err(DtError::validation("单聊升序需要明确的 start")),
            }
        }
        let forward = asc;
        let direction = if forward { "newer" } else { "older" };
        let time = if !range.configured {
            now_cst()
        } else if asc {
            range
                .start
                .map(|s| s.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
                .unwrap_or_else(now_cst)
        } else if let Some(e) = range.end {
            e.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
        } else {
            now_cst()
        };
        let mut params = Map::new();
        params.insert("time".into(), json!(time));
        params.insert("forward".into(), json!(forward));
        let explicit_limit = o.limit.filter(|l| *l > 0).map(u64::from);
        if let Some(l) = explicit_limit.or(o.page_all.then_some(ALL_PAGE_SIZE)) {
            params.insert("limit".into(), json!(l));
        }
        let (tool, gid) = match &target {
            ResolvedTarget::Group(g) => {
                params.insert("openconversation_id".into(), json!(g));
                params.insert("mark_as_read".into(), json!(false));
                ("list_conversation_message_v2", g.clone())
            }
            ResolvedTarget::OpenDingTalkId(id) => {
                params.insert("openDingTalkId".into(), json!(id));
                ("list_individual_chat_message", String::new())
            }
            ResolvedTarget::UserId(id) => {
                params.insert("userId".into(), json!(id));
                ("list_individual_chat_message", String::new())
            }
        };

        // ---------- 读取 ----------
        let mut l = PageLedger::default();
        let mut raw: Vec<Value> = Vec::new();
        let mut next_page: Option<Value> = None;
        let pages = if o.page_all { page_limit } else { 1 };
        let base = explicit_limit.unwrap_or(ALL_PAGE_SIZE);
        let max = o.max_items.map(u64::from).unwrap_or(0);
        let mut seen_ids = HashSet::new();
        let mut seen_cursors = HashSet::new();
        while l.pages < pages {
            page_delay(o.page_delay_ms.unwrap_or(0), l.pages).await;
            if o.page_all {
                params.insert(
                    "limit".into(),
                    json!(super::request_size(base, max, raw.len() as u64)),
                );
            }
            let data = match self
                .caller()
                .call("chat", tool, Value::Object(params.clone()))
                .await
            {
                Ok(d) => d,
                Err(e) if l.pages == 0 => return Err(e),
                Err(e) => {
                    l.stop("read_failure", Some(failure(l.pages + 1, "read", e)));
                    break;
                }
            };
            if let Err(e) = chatmsg::strict_collection(&data, &["messages", "items", "list"]) {
                if l.pages == 0 && !o.page_all {
                    return Err(e);
                }
                l.stop(
                    "response_shape_error",
                    Some(failure(l.pages + 1, "response_shape", e)),
                );
                break;
            }
            l.pages += 1;
            let page_rows = chatmsg::list_message_items(&data);
            let raw_count = page_rows.len();
            let (kept, terminal, bad) = range.filter(page_rows);
            if !bad.is_empty() {
                l.failures.push(json!({ "stage": "time_filter", "messageIds": bad, "error": "消息时间无法解析，无法判断是否在时间范围内" }));
                l.stop("time_filter_error", None);
                raw.extend(chatmsg::dedupe_by_id(&mut seen_ids, kept));
                break;
            }
            let mut more_eligible = false;
            for r in chatmsg::dedupe_by_id(&mut seen_ids, kept) {
                if max > 0 && raw.len() as u64 >= max {
                    more_eligible = true;
                    continue;
                }
                raw.push(r);
            }
            if terminal {
                if max > 0 && more_eligible {
                    l.truncated_result = true;
                    l.has_more = true;
                    l.stop("result_limit", None);
                } else {
                    l.complete = true;
                    l.has_more = false;
                    l.stop(if asc { "range_end" } else { "range_start" }, None);
                }
                break;
            }
            let pg = chatmsg::pagination(&data);
            let Some(has_more) = pg.has_more else {
                l.pagination_known = false;
                l.stop(
                    "pagination_error",
                    Some(failure(
                        l.pages,
                        "pagination",
                        "下层未返回可靠的 hasMore，无法证明消息完整",
                    )),
                );
                break;
            };
            l.has_more = has_more;
            let cursor = cursor_ms(&pg.next_cursor);
            if max > 0 && raw.len() as u64 >= max && (has_more || more_eligible) {
                l.has_more = true;
                l.truncated_result = true;
                if more_eligible {
                    l.stop(
                        "pagination_error",
                        Some(failure(
                            l.pages,
                            "pagination",
                            "本页符合条件的消息超过剩余额度，无法生成不跳项的续页游标",
                        )),
                    );
                } else {
                    l.stop("result_limit", None);
                    if let Some(c) = cursor {
                        next_page = Some(
                            json!({ "direction": direction, "time": ms_to_rfc3339(c), "nextCursor": pg.next_cursor }),
                        );
                    }
                }
                break;
            }
            if !has_more {
                l.complete = true;
                l.stop("source_complete", None);
                break;
            }
            if raw_count == 0 {
                l.stop(
                    "pagination_error",
                    Some(failure(
                        l.pages,
                        "pagination",
                        "hasMore=true 但当前页没有消息",
                    )),
                );
                break;
            }
            let Some(c) = cursor else {
                l.stop(
                    "pagination_error",
                    Some(failure(
                        l.pages,
                        "pagination",
                        "hasMore=true 但 nextCursor 不是有效的毫秒时间",
                    )),
                );
                break;
            };
            if !seen_cursors.insert(c) {
                l.stop(
                    "pagination_error",
                    Some(failure(l.pages, "pagination", "毫秒 nextCursor 停滞")),
                );
                break;
            }
            next_page = Some(
                json!({ "direction": direction, "time": ms_to_rfc3339(c), "nextCursor": pg.next_cursor }),
            );
            if !o.page_all {
                l.stop("single_page", None);
                break;
            }
            params.insert("time".into(), json!(ms_to_rfc3339(c)));
        }
        l.after_loop(pages);
        if !o.page_all && l.stop_reason == "page_limit" {
            l.stop_reason = "single_page".into();
            l.truncated_page = false;
        }

        // ---------- 发送人过滤 ----------
        let mut extra = Map::new();
        if !o.sender.is_empty() {
            let mut ids: HashSet<String> = HashSet::new();
            let mut resolved = Vec::new();
            let mut unverified = Vec::new();
            for s in &o.sender {
                match resolver::resolve_sender(self.caller(), s).await {
                    Ok((u, mt)) => {
                        if mt == "unverified_user_id" {
                            unverified.push(s.clone());
                        }
                        ids.extend(
                            [u.user_id.clone(), u.open_dingtalk_id.clone()]
                                .into_iter()
                                .filter(|x| !x.is_empty()),
                        );
                        resolved.push(json!({ "query": s, "matchType": mt, "selected": { "userId": u.user_id, "openDingTalkId": u.open_dingtalk_id, "name": u.name } }));
                    }
                    Err(e) => {
                        l.failures.push(json!({ "stage": "sender_resolution", "inputs": o.sender, "error": e.to_string() }));
                        raw.clear();
                        extra.insert("senderFilter".into(), json!({ "requested": true, "inputs": o.sender, "applied": false, "status": "resolution_failed" }));
                        l.stop("sender_resolution_failed", None);
                        break;
                    }
                }
            }
            if !extra.contains_key("senderFilter") {
                let unverifiable: Vec<String> = raw
                    .iter()
                    .filter(|r| {
                        chatmsg::sender_id(r)
                            .map(|v| chatmsg::scalar_string(&v))
                            .unwrap_or_default()
                            .is_empty()
                    })
                    .map(stable_message_id)
                    .collect();
                raw.retain(|r| {
                    ids.contains(
                        &chatmsg::sender_id(r)
                            .map(|v| chatmsg::scalar_string(&v))
                            .unwrap_or_default(),
                    )
                });
                let mut status = "applied";
                if !unverifiable.is_empty() {
                    l.failures.push(json!({ "stage": "sender_scope_verification", "error": "部分消息缺少发送人 ID，无法确认是否属于指定发送人", "unverifiableMessageIds": unverifiable }));
                    status = "scope_unverified";
                }
                if !unverified.is_empty() {
                    extra.insert("warnings".into(), json!([{ "kind": "sender_identity_unverified", "inputs": unverified, "message": "通讯录未能确认这些发送人，按 userId 原样过滤" }]));
                    extra.insert("warningCount".into(), json!(1));
                    l.complete = false;
                    if l.stop_reason == "source_complete" {
                        l.stop_reason = "identity_unverified".into();
                    }
                    if status == "applied" {
                        status = "identity_unverified";
                    }
                }
                extra.insert("resolvedFilters".into(), json!({ "senders": resolved }));
                extra.insert("senderFilter".into(), json!({ "requested": true, "inputs": o.sender, "applied": true, "status": status, "unverifiedInputs": unverified }));
            }
        } else {
            extra.insert(
                "senderFilter".into(),
                json!({ "requested": false, "applied": false, "status": "not_requested" }),
            );
        }

        // ---------- 补查 ----------
        let mut views = std::collections::HashMap::new();
        if l.failures.is_empty() {
            if o.with_threads {
                let (lg, v, _) =
                    chatmsg::enrich_details(self.caller(), &mut raw, false, o.no_reactions).await;
                if lg["complete"] == false {
                    l.complete = false;
                }
                for f in lg["failures"].as_array().cloned().unwrap_or_default() {
                    l.failures.push(f);
                }
                extra.insert("enrichment".into(), lg);
                views = v;
            } else if !o.no_reactions {
                let (_, f) = chatmsg::enrich_reactions(self.caller(), &mut raw).await;
                if !f.is_empty() {
                    l.complete = false;
                    l.failures.extend(f);
                }
            }
        }

        chatmsg::sort_by_create_time(&mut raw, asc);
        let rows: Vec<Value> = raw
            .iter()
            .map(|r| {
                let mut p = project_message(r, !o.no_reactions);
                if let Some(v) = views.get(&stable_message_id(r)) {
                    p["thread"] = v.clone();
                }
                p
            })
            .collect();
        let mut payload = chatmsg::new_list_payload(rows);
        ledger(&mut payload, &l);
        if range.configured {
            payload.insert("queryRange".into(), range.metadata());
        }
        if l.has_more {
            if let Some(n) = &next_page {
                payload.insert("nextPage".into(), n.clone());
            }
        }
        for (k, v) in extra {
            payload.insert(k, v);
        }
        self.maybe_download(&mut payload, &raw, &gid, &o.download)
            .await;
        Ok(finish(payload, TOOL))
    }
}
