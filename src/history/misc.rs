//! 收藏、话题回复、批量取详情、最近会话。

use crate::types::SortOrder;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, Utc};
use serde_json::{json, Map, Value};

use super::{failure, finish, ledger, page_delay, request_size, DownloadTo, PageLedger};
use crate::bot::{ApiResult, Client};
use crate::dingtalk::chatmsg::{self, project_message, stable_message_id};
use crate::dingtalk::{chat, DtError, DtResult};

/// (会话 ID, 名称, 类型, 最近消息毫秒)
type ConvRow = (String, String, String, i64);

/// `list_flagged_messages` 选项（对应 `chat +flag-list`）。
#[derive(Debug, Clone, Default)]
pub struct FlagListOptions {
    /// 1-30（默认 20）
    pub page_size: Option<u32>,
    pub cursor: Option<u64>,
    pub page_all: bool,
    /// 默认 20，最大 500
    pub page_limit: Option<u32>,
    pub max_items: Option<u32>,
    pub page_delay_ms: Option<u64>,
    /// 不补全收藏对应的消息详情
    pub no_enrich: bool,
    pub no_reactions: bool,
    pub with_threads: bool,
}

/// `list_thread_replies` 选项（对应 `chat +thread-replies`）。`message_id` 与 `group + thread_id` 二选一。
#[derive(Debug, Clone, Default)]
pub struct ThreadRepliesOptions {
    /// 话题主消息 openMessageId
    pub message_id: Option<String>,
    /// 群 cid（用 thread_id 时必填）
    pub group: Option<String>,
    pub thread_id: Option<String>,
    /// 每页条数
    pub limit: Option<u32>,
    /// 排序，默认 `Desc`；`Asc` 需要 page_all
    pub order: Option<SortOrder>,
    pub page_all: bool,
    /// 默认 50，最大 500
    pub page_limit: Option<u32>,
    /// 续页游标（毫秒）
    pub page_token: Option<String>,
    /// 起始时间（RFC3339 / `YYYY-MM-DD HH:mm:ss`），与 page_token 互斥
    pub time: Option<String>,
    pub page_delay_ms: Option<u64>,
    pub no_reactions: bool,
    pub download: DownloadTo,
}

/// `get_messages_by_ids_with` 选项（对应 `chat +messages-mget`）。
#[derive(Debug, Clone, Default)]
pub struct MgetOptions {
    pub no_reactions: bool,
    pub no_threads: bool,
    pub download: DownloadTo,
}

/// `list_recent_conversations` 选项（对应 `chat +recent-conversations`）。
#[derive(Debug, Clone, Default)]
pub struct RecentConversationsOptions {
    /// 开始时间（含），省略为 end 前 24 小时
    pub start: Option<String>,
    /// 结束时间（不含），省略为当前时间
    pub end: Option<String>,
    /// 每页消息数 1-100（默认 100）
    pub limit: Option<u32>,
    /// 自动分页上限 1-500（默认 50）
    pub page_limit: Option<u32>,
    /// 续页游标（必须同时带原查询的 start / end）
    pub cursor: Option<String>,
    /// 翻页间隔毫秒（默认 200）
    pub page_delay_ms: Option<u64>,
    /// 总超时秒数（默认 300，最大 3600）
    pub total_timeout_seconds: Option<u64>,
}

fn int_cursor(v: &Option<Value>) -> Result<u64, ()> {
    match v {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.fract() == 0.0 && *f >= 0.0)
                    .map(|f| f as u64)
            })
            .ok_or(()),
        Some(Value::String(s)) if s.trim().is_empty() || s.trim() == "0" => Ok(0),
        Some(Value::String(s)) => s.trim().parse().map_err(|_| ()),
        _ => Err(()),
    }
}

impl Client {
    /* ---------------- 收藏 ---------------- */

    /// 我的收藏（`im/list_message_favorites`），支持自动翻页、消息详情 / reaction / 话题补查。
    pub async fn list_flagged_messages(&self, o: FlagListOptions) -> ApiResult {
        match self.flag_list_inner(o).await {
            Ok(r) => r,
            Err(e) => super::fail(e, "im/list_message_favorites"),
        }
    }

    async fn flag_list_inner(&self, o: FlagListOptions) -> DtResult<ApiResult> {
        let size = u64::from(o.page_size.unwrap_or(20));
        if !(1..=30).contains(&size) {
            return Err(DtError::validation("page_size 必须在 1-30 之间"));
        }
        if o.with_threads && o.no_enrich {
            return Err(DtError::validation("with_threads 不能与 no_enrich 同用"));
        }
        let page_limit = o.page_limit.unwrap_or(20) as usize;
        if !(1..=500).contains(&page_limit) {
            return Err(DtError::validation("page_limit 必须在 1-500 之间"));
        }
        let pages = if o.page_all { page_limit } else { 1 };
        let max = o.max_items.map(u64::from).unwrap_or(0);
        let mut cursor = o.cursor.unwrap_or(0);
        let mut seen_c = HashSet::from([cursor]);
        let mut seen = HashSet::new();
        let mut items: Vec<Value> = Vec::new();
        let mut l = PageLedger::default();
        let mut next = 0u64;
        while l.pages < pages {
            page_delay(o.page_delay_ms.unwrap_or(0), l.pages).await;
            let req = request_size(size, max, items.len() as u64);
            let data = match self
                .caller()
                .call(
                    "im",
                    "list_message_favorites",
                    json!({ "cursor": cursor, "size": req.to_string() }),
                )
                .await
            {
                Ok(d) => d,
                Err(e) if l.pages == 0 => return Err(e),
                Err(e) => {
                    l.stop("read_failure", Some(json!({ "page": l.pages + 1, "stage": "read", "cursor": cursor, "error": e.to_string() })));
                    break;
                }
            };
            l.pages += 1;
            let rows =
                chatmsg::items_by_keys(&data, &["items", "favorites", "messageFavorites", "list"]);
            let n = rows.len() as u64;
            let mut overflow = false;
            for r in rows {
                let id = chatmsg::first_string(&r, &["openMessageId", "messageId", "itemId", "id"]);
                if !id.is_empty() && !seen.insert(id) {
                    continue;
                }
                if max > 0 && items.len() as u64 >= max {
                    overflow = true;
                    l.truncated_result = true;
                    continue;
                }
                items.push(r);
            }
            let pg = chatmsg::pagination(&data);
            let nc = int_cursor(&pg.next_cursor);
            let has_more = match pg.has_more {
                Some(h) => h,
                None if nc.is_ok_and(|c| c > 0) => true,
                None if n < req => {
                    l.pagination_known = false;
                    l.stop("pagination_unknown", Some(json!({ "stage": "pagination", "error": "下游未声明耗尽，短页不能证明完整" })));
                    break;
                }
                None => {
                    l.stop(
                        "pagination_error",
                        Some(failure(
                            l.pages,
                            "pagination",
                            "满页但缺少 hasMore / nextCursor",
                        )),
                    );
                    break;
                }
            };
            l.has_more = has_more;
            if overflow {
                l.has_more = true;
                next = 0;
                l.stop(
                    "pagination_error",
                    Some(failure(
                        l.pages,
                        "pagination",
                        "本页结果超过剩余额度，无法生成不跳项的续页游标",
                    )),
                );
                break;
            }
            if !has_more {
                l.complete = true;
                next = 0;
                l.stop("source_complete", None);
                break;
            }
            let c = match nc {
                Ok(c) if c > 0 && !seen_c.contains(&c) => c,
                _ => {
                    l.stop(
                        "pagination_error",
                        Some(failure(
                            l.pages,
                            "pagination",
                            "nextCursor 缺失、无效或停滞",
                        )),
                    );
                    break;
                }
            };
            next = c;
            if !o.page_all {
                l.stop("single_page", None);
                break;
            }
            seen_c.insert(c);
            cursor = c;
            if max > 0 && items.len() as u64 >= max {
                l.stop("result_limit", None);
                break;
            }
        }
        if o.page_all {
            l.after_loop(pages);
        }
        let mut p = Map::new();
        p.insert("count".into(), json!(items.len()));
        ledger(&mut p, &l);
        p.insert("nextCursor".into(), json!(next));
        if !o.no_enrich && !items.is_empty() {
            let mut efail: Vec<Value> = Vec::new();
            let mut ids: Vec<String> = Vec::new();
            for it in &items {
                let id = chatmsg::first_string(it, &["openMessageId", "messageId"]);
                if id.is_empty() {
                    efail.push(json!({ "stage": "favorite-enrichment", "reason": "message_identity_missing" }));
                } else if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let mut details: HashMap<String, Value> = HashMap::new();
            let mut dup = HashSet::new();
            // 并发预取各批，按批次顺序处理；某批失败即停止（与串行一致），未消费的预取随 stream 丢弃
            let chunks: Vec<&[String]> = ids.chunks(50).collect();
            let mut fetched = {
                use futures_util::StreamExt;
                futures_util::stream::iter(chunks.iter().map(|chunk| {
                    self.caller()
                        .call("im", "list_messages_by_ids", json!({ "openMsgIds": chunk }))
                }))
                .buffered(4)
            };
            for chunk in &chunks {
                let Some(d) = futures_util::StreamExt::next(&mut fetched).await else {
                    break;
                };
                let Some(coll) = d.ok().as_ref().and_then(chatmsg::mget_collection) else {
                    efail.push(json!({ "stage": "favorite-enrichment", "messageIds": chunk, "reason": "read_failed_or_unknown" }));
                    break;
                };
                for m in coll {
                    let id = stable_message_id(&m);
                    if !chunk.contains(&id) {
                        continue;
                    }
                    if details.insert(id.clone(), m).is_some() {
                        dup.insert(id);
                    }
                }
            }
            for id in &dup {
                details.remove(id);
                efail.push(json!({ "stage": "favorite-enrichment", "messageId": id, "reason": "duplicate_identity" }));
            }
            for it in &items {
                let id = chatmsg::first_string(it, &["openMessageId", "messageId"]);
                let want = chatmsg::first_string(it, &["openConversationId", "conversationId"]);
                if let Some(d) = details.get(&id) {
                    let got = chatmsg::conversation_id(d)
                        .map(chatmsg::scalar_string)
                        .unwrap_or_default();
                    if !want.is_empty() && got != want {
                        efail.push(json!({ "stage": "favorite-enrichment", "messageId": id, "reason": "conversation_mismatch" }));
                        details.remove(&id);
                    }
                } else if !id.is_empty() && !dup.contains(&id) {
                    efail.push(json!({ "stage": "favorite-enrichment", "messageId": id, "reason": "not_returned" }));
                }
            }
            let mut valid: Vec<Value> =
                ids.iter().filter_map(|i| details.get(i).cloned()).collect();
            let mut views = HashMap::new();
            let mut thread_complete = true;
            if o.with_threads {
                let (lg, v, _) =
                    chatmsg::enrich_details(self.caller(), &mut valid, false, o.no_reactions).await;
                thread_complete = lg["complete"] != false;
                efail.extend(lg["failures"].as_array().cloned().unwrap_or_default());
                views = v;
            } else if !o.no_reactions {
                let (_, f) = chatmsg::enrich_reactions(self.caller(), &mut valid).await;
                efail.extend(f);
            }
            let by_id: HashMap<String, Value> = valid
                .into_iter()
                .map(|m| (stable_message_id(&m), m))
                .collect();
            for it in items.iter_mut() {
                let id = chatmsg::first_string(it, &["openMessageId", "messageId"]);
                if let (Some(d), Some(o2)) = (by_id.get(&id), it.as_object_mut()) {
                    o2.insert("message".into(), project_message(d, !o.no_reactions));
                    if o.with_threads {
                        o2.insert("enrichmentComplete".into(), json!(thread_complete));
                        if let Some(v) = views.get(&id) {
                            o2.insert("thread".into(), v.clone());
                        }
                    }
                }
            }
            p.insert(
                "enrichmentComplete".into(),
                json!(efail.is_empty() && thread_complete),
            );
            if !efail.is_empty() {
                let mut all = p["failures"].as_array().cloned().unwrap_or_default();
                all.extend(efail);
                p.insert("failedCount".into(), json!(all.len()));
                p.insert("failures".into(), Value::Array(all));
                p.insert("complete".into(), json!(false));
            }
        }
        p.insert("items".into(), Value::Array(items));
        Ok(finish(p, "im/list_message_favorites"))
    }

    /* ---------------- 话题回复 ---------------- */

    /// 话题回复（`chat/list_topic_replies`），支持自动翻页、正序、reaction 补查、资源下载。
    pub async fn list_thread_replies(&self, o: ThreadRepliesOptions) -> ApiResult {
        match self.thread_replies_inner(o).await {
            Ok(r) => r,
            Err(e) => super::fail(e, "chat/list_topic_replies"),
        }
    }

    async fn thread_replies_inner(&self, o: ThreadRepliesOptions) -> DtResult<ApiResult> {
        o.download.validate()?;
        let nz = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let (mid, group, tid) = (nz(&o.message_id), nz(&o.group), nz(&o.thread_id));
        if mid.is_some() == tid.is_some() {
            return Err(DtError::validation(
                "message_id 与 thread_id 必须且只能指定一个",
            ));
        }
        if tid.is_some() && group.is_none() {
            return Err(DtError::validation("使用 thread_id 时必须指定 group"));
        }
        if o.time.is_some() && o.page_token.is_some() {
            return Err(DtError::validation("time 与 page_token 互斥"));
        }
        let asc = match o.order.map(SortOrder::as_str) {
            None | Some("desc") => false,
            Some("asc") => true,
            Some(x) => {
                return Err(DtError::validation(format!(
                    "order 只能是 asc 或 desc，收到 {x}"
                )))
            }
        };
        if asc && !o.page_all {
            return Err(DtError::validation("order=asc 需要 page_all"));
        }
        let page_limit = o.page_limit.unwrap_or(50) as usize;
        if !(1..=500).contains(&page_limit) {
            return Err(DtError::validation("page_limit 必须在 1-500 之间"));
        }
        let (cid, thread, from_msg) = match (mid, tid) {
            (Some(m), _) => {
                let d = self
                    .caller()
                    .call("im", "list_messages_by_ids", json!({ "openMsgIds": [m] }))
                    .await?;
                let row = chatmsg::items_by_keys(
                    &d,
                    &[
                        "replies", "list", "items", "messages", "records", "data", "result",
                    ],
                )
                .into_iter()
                .find(|r| stable_message_id(r) == m)
                .ok_or_else(|| DtError::api("找不到话题主消息"))?;
                let cid = chatmsg::conversation_id(&row)
                    .map(chatmsg::scalar_string)
                    .unwrap_or_default();
                let th = chatmsg::thread_id(&row)
                    .map(chatmsg::scalar_string)
                    .unwrap_or_default();
                if cid.is_empty() || th.is_empty() {
                    return Err(DtError::api(
                        "源消息没有话题上下文（缺少会话 ID 或话题 ID）",
                    ));
                }
                if group.as_ref().is_some_and(|g| *g != cid) {
                    return Err(DtError::validation("group 与源消息所在会话不一致"));
                }
                (cid, th, Some(m))
            }
            (None, Some(t)) => (group.clone().unwrap(), t, None),
            _ => unreachable!(),
        };
        let to_start = |v: &str| -> String {
            match v.trim().parse::<i64>() {
                Ok(ms) if ms > 0 => chatmsg::ms_to_rfc3339(ms),
                _ => v.to_string(),
            }
        };
        let mut params = Map::new();
        params.insert("openconversationId".into(), json!(cid));
        params.insert("topicId".into(), json!(thread));
        params.insert("forward".into(), json!(false));
        if let Some(t) = o.time.as_deref().or(o.page_token.as_deref()) {
            params.insert("startTime".into(), json!(to_start(t)));
        }
        if let Some(lim) = o.limit.filter(|x| *x > 0) {
            params.insert("pageSize".into(), json!(lim));
        }
        let pages = if o.page_all { page_limit } else { 1 };
        let mut l = PageLedger::default();
        let mut raw: Vec<Value> = Vec::new();
        let mut seen = HashSet::new();
        let mut seen_c = HashSet::new();
        let mut next_page: Option<Value> = None;
        while l.pages < pages {
            page_delay(o.page_delay_ms.unwrap_or(0), l.pages).await;
            let data = match self
                .caller()
                .call("chat", "list_topic_replies", Value::Object(params.clone()))
                .await
            {
                Ok(d) => d,
                Err(e) => {
                    if !o.page_all {
                        return Err(e);
                    }
                    l.stop("read_failure", Some(failure(l.pages + 1, "read", e)));
                    break;
                }
            };
            l.pages += 1;
            let rows = chatmsg::items_by_keys(
                &data,
                &[
                    "replies", "list", "items", "messages", "records", "data", "result",
                ],
            );
            let n = rows.len();
            raw.extend(chatmsg::dedupe_by_id(&mut seen, rows));
            let pg = chatmsg::pagination(&data);
            let Some(has_more) = pg.has_more else {
                l.pagination_known = false;
                l.stop("pagination_error", Some(json!({ "stage": "pagination", "error": "下层未返回可靠的 hasMore，无法证明话题回复完整" })));
                break;
            };
            l.has_more = has_more;
            if !has_more {
                l.complete = true;
                l.stop("source_complete", None);
                break;
            }
            if o.page_all && n == 0 {
                l.stop(
                    "pagination_error",
                    Some(failure(
                        l.pages,
                        "pagination",
                        "hasMore=true 但当前页没有回复",
                    )),
                );
                break;
            }
            let Some(ms) = chatmsg::cursor_ms(&pg.next_cursor) else {
                l.pagination_known = !o.page_all && false;
                l.stop(
                    "pagination_error",
                    Some(failure(
                        l.pages,
                        "pagination",
                        "hasMore=true 但 nextCursor 无效",
                    )),
                );
                break;
            };
            if !seen_c.insert(ms) {
                l.stop(
                    "pagination_error",
                    Some(failure(l.pages, "pagination", "nextCursor 停滞")),
                );
                break;
            }
            let t = chatmsg::ms_to_rfc3339(ms);
            next_page =
                Some(json!({ "direction": "older", "time": t, "nextCursor": pg.next_cursor }));
            if !o.page_all {
                l.stop("single_page", None);
                break;
            }
            params.insert("startTime".into(), json!(t));
        }
        if o.page_all {
            l.after_loop(pages);
        }
        if l.failures.is_empty() && !o.no_reactions && !raw.is_empty() {
            let (_, f) = chatmsg::enrich_reactions(self.caller(), &mut raw).await;
            if !f.is_empty() {
                l.complete = false;
                l.failures = f;
            }
        }
        if asc {
            raw.reverse();
        }
        let rows: Vec<Value> = raw
            .iter()
            .map(|m| project_message(m, !o.no_reactions))
            .collect();
        let mut p = Map::new();
        p.insert("contractVersion".into(), json!(chatmsg::LIST_CONTRACT));
        p.insert("count".into(), json!(rows.len()));
        p.insert("replies".into(), Value::Array(rows));
        ledger(&mut p, &l);
        if l.has_more {
            if let Some(n) = next_page {
                p.insert("nextPage".into(), n);
            }
        }
        p.insert("order".into(), json!(if asc { "asc" } else { "desc" }));
        p.insert(
            "orderScope".into(),
            json!(if p["complete"] == true {
                "complete_result"
            } else {
                "fetched_pages"
            }),
        );
        p.insert("conversationId".into(), json!(cid));
        p.insert("threadId".into(), json!(thread));
        if let Some(m) = from_msg {
            p.insert("resolvedFromMessageId".into(), json!(m));
        }
        self.maybe_download(&mut p, &raw, &cid, &o.download).await;
        Ok(finish(p, "chat/list_topic_replies"))
    }

    /* ---------------- 批量取详情 ---------------- */

    /// 按消息 ID 批量取详情（1-50 条），默认补查话题回复与 reaction（同 `chat +messages-mget`）。
    pub async fn get_messages_by_ids_with<S: AsRef<str>>(
        &self,
        ids: &[S],
        o: MgetOptions,
    ) -> ApiResult {
        match self.mget_inner(ids, o).await {
            Ok(r) => r,
            Err(e) => super::fail(e, "im/list_messages_by_ids"),
        }
    }

    /// 按消息 ID 批量取详情（不补查 reaction / 话题，与 dws-bot 行为一致）。
    pub async fn get_messages_by_ids<S: AsRef<str>>(&self, ids: &[S]) -> ApiResult {
        self.get_messages_by_ids_with(
            ids,
            MgetOptions {
                no_reactions: true,
                no_threads: true,
                ..Default::default()
            },
        )
        .await
    }

    async fn mget_inner<S: AsRef<str>>(&self, ids: &[S], o: MgetOptions) -> DtResult<ApiResult> {
        o.download.validate()?;
        let mut want: Vec<String> = Vec::new();
        for i in ids {
            let i = i.as_ref().trim();
            if !i.is_empty() && !want.iter().any(|x| x == i) {
                want.push(i.to_string());
            }
        }
        if want.is_empty() || want.len() > 50 {
            return Err(DtError::validation("消息 ID 去重后必须为 1-50 条"));
        }
        let mut found: HashMap<String, Value> = HashMap::new();
        let mut reasons: HashMap<String, Value> = HashMap::new();
        let mut batch_requests = 0usize;
        let mut aborted = false;
        let mut stack = vec![want.clone()];
        while let Some(batch) = stack.pop() {
            if aborted {
                for id in batch {
                    reasons.insert(id, json!({ "reason": "query_aborted" }));
                }
                continue;
            }
            batch_requests += 1;
            match self
                .caller()
                .call("im", "list_messages_by_ids", json!({ "openMsgIds": batch }))
                .await
            {
                Ok(d) => {
                    for m in chatmsg::search_items(&d) {
                        let id = stable_message_id(&m);
                        if batch.contains(&id) {
                            found.entry(id).or_insert(m);
                        }
                    }
                }
                Err(e)
                    if e.code.as_deref() == Some("PARAM_ERROR")
                        || e.message.contains("invalid openMsgId") =>
                {
                    if batch.len() == 1 {
                        reasons.insert(
                            batch[0].clone(),
                            json!({ "reason": "invalid_message_id", "error": e.to_string() }),
                        );
                    } else {
                        let mid = batch.len() / 2;
                        stack.push(batch[mid..].to_vec());
                        stack.push(batch[..mid].to_vec());
                    }
                }
                Err(e) => {
                    if found.is_empty() && reasons.is_empty() && batch_requests == 1 {
                        return Err(e);
                    }
                    aborted = true;
                    for id in batch {
                        reasons.insert(id, json!({ "reason": "query_aborted", "error": e.to_string(), "causeCategory": format!("{:?}", e.kind), "serverErrorCode": e.code }));
                    }
                }
            }
        }
        let not_found: Vec<String> = want
            .iter()
            .filter(|i| !found.contains_key(*i))
            .cloned()
            .collect();
        if found.is_empty()
            && reasons
                .values()
                .any(|r| r["reason"] == "invalid_message_id")
        {
            return Err(DtError::validation("消息 ID 全部无效"));
        }
        let failures: Vec<Value> = not_found
            .iter()
            .map(|id| {
                let mut f = json!({ "stage": "mget", "messageId": id, "reason": "not_returned", "error": "服务端未返回该消息" });
                if let Some(r) = reasons.get(id).and_then(Value::as_object) {
                    for (k, v) in r {
                        f[k] = v.clone();
                    }
                }
                f
            })
            .collect();
        let mut rows: Vec<Value> = want.iter().filter_map(|i| found.get(i).cloned()).collect();
        let (enrichment, views) = if aborted {
            (
                json!({ "complete": false, "enrichedCount": 0, "stopReason": "query_aborted" }),
                HashMap::new(),
            )
        } else {
            let (lg, v, _) =
                chatmsg::enrich_details(self.caller(), &mut rows, o.no_threads, o.no_reactions)
                    .await;
            (lg, v)
        };
        let projected: Vec<Value> = rows
            .iter()
            .map(|m| {
                let mut p = project_message(m, !o.no_reactions);
                if let Some(obj) = p.as_object_mut() {
                    for k in ["sender", "text", "createTime"] {
                        if obj.get(k).is_some_and(Value::is_null) {
                            obj.remove(k);
                        }
                    }
                    if let Some(t) = chatmsg::message_type(m) {
                        obj.insert("msgType".into(), t.clone());
                    }
                }
                if let Some(v) = views.get(&stable_message_id(m)) {
                    p["thread"] = v.clone();
                }
                p
            })
            .collect();
        let mut p = Map::new();
        p.insert("contractVersion".into(), json!(chatmsg::LIST_CONTRACT));
        p.insert("requestedCount".into(), json!(want.len()));
        p.insert("foundCount".into(), json!(rows.len()));
        p.insert("notFoundCount".into(), json!(not_found.len()));
        p.insert("notFoundMessageIds".into(), json!(not_found));
        p.insert("messages".into(), Value::Array(projected));
        p.insert(
            "complete".into(),
            json!(not_found.is_empty() && enrichment["complete"] == true),
        );
        p.insert("messagesComplete".into(), json!(not_found.is_empty()));
        p.insert("enrichedCount".into(), enrichment["enrichedCount"].clone());
        p.insert("enrichment".into(), enrichment);
        p.insert("batchRequests".into(), json!(batch_requests));
        p.insert("hasMore".into(), json!(false));
        p.insert("nextCursor".into(), json!(""));
        p.insert("paginationKnown".into(), json!(true));
        p.insert("pagesFetched".into(), json!(1));
        p.insert("failedCount".into(), json!(failures.len()));
        p.insert("failures".into(), Value::Array(failures));
        self.maybe_download(&mut p, &rows, "", &o.download).await;
        // dws 这里总是成功退出：不完整信息在 complete / failures 里
        Ok(super::ok(p, "im/list_messages_by_ids"))
    }

    /* ---------------- 最近会话 ---------------- */

    /// 时间窗内有新消息的会话（`chat/search_messages_by_time_range`，自动翻页并按会话聚合）。默认最近 24 小时。
    pub async fn list_recent_conversations(&self, o: RecentConversationsOptions) -> ApiResult {
        match self.recent_inner(o).await {
            Ok(r) => r,
            Err(e) => super::fail(e, "chat/search_messages_by_time_range"),
        }
    }

    async fn recent_inner(&self, o: RecentConversationsOptions) -> DtResult<ApiResult> {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let parse = |s: &str| -> DtResult<DateTime<Utc>> {
            if s.trim().is_empty() {
                return Err(DtError::validation("时间不能为空"));
            }
            let frac = crate::util::static_regex!(r"[.,]0*[1-9]");
            if frac.is_match(s) {
                return Err(DtError::validation("时间不支持小数秒"));
            }
            chat::parse_user_time(s)
        };
        let end = match &o.end {
            Some(e) => parse(e)?,
            None => DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap(),
        };
        let start = match &o.start {
            Some(s) => parse(s)?,
            None => end - chrono::Duration::hours(24),
        };
        if end <= start {
            return Err(DtError::validation("end 必须晚于 start"));
        }
        let limit = o.limit.unwrap_or(100);
        let page_limit = o.page_limit.unwrap_or(50) as usize;
        let delay = o.page_delay_ms.unwrap_or(200);
        let total = o.total_timeout_seconds.unwrap_or(300);
        if !(1..=100).contains(&limit)
            || !(1..=500).contains(&page_limit)
            || delay > 60_000
            || !(1..=3600).contains(&total)
        {
            return Err(DtError::validation("limit 1-100、page_limit 1-500、page_delay_ms 0-60000、total_timeout_seconds 1-3600"));
        }
        let mut cursor = o
            .cursor
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| "0".into());
        if cursor != "0" && (o.start.is_none() || o.end.is_none()) {
            return Err(DtError::validation(
                "续页 cursor 必须同时给出原查询的 start 和 end",
            ));
        }
        let initial = cursor.clone();
        let deadline = Instant::now() + Duration::from_secs(total);
        let (sms, ems) = (start.timestamp_millis(), end.timestamp_millis());
        let mut seen = HashSet::from([cursor.clone()]);
        let mut convs: Vec<(String, String, String, i64)> = Vec::new(); // id, name, type, latest
        let mut pages = 0usize;
        let mut exhausted = false;
        let mut page_err: Option<DtError> = None;
        while pages < page_limit {
            if pages > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            if Instant::now() >= deadline {
                page_err = Some(DtError::network("超过总超时 total_timeout_seconds"));
                break;
            }
            let args = json!({ "startTime": chat::cn_time(start), "endTime": chat::cn_time(end), "limit": limit, "cursor": cursor });
            let left = deadline.saturating_duration_since(Instant::now());
            let data = match tokio::time::timeout(
                left,
                self.caller()
                    .call("chat", "search_messages_by_time_range", args),
            )
            .await
            {
                Ok(Ok(d)) => d,
                Ok(Err(e)) => {
                    page_err = Some(e);
                    break;
                }
                Err(_) => {
                    page_err = Some(DtError::network("超过总超时 total_timeout_seconds"));
                    break;
                }
            };
            let staged = (|| -> DtResult<(bool, String, Vec<ConvRow>)> {
                let r = data
                    .get("result")
                    .filter(|r| r.is_object())
                    .ok_or_else(|| DtError::api("响应缺少 result"))?;
                let more = r
                    .get("hasMore")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| DtError::api("响应缺少 hasMore"))?;
                let next = r
                    .get("nextCursor")
                    .map(chatmsg::scalar_string)
                    .filter(|s| s != "<nil>" && s != "null")
                    .unwrap_or_default();
                if more && next.is_empty() {
                    return Err(DtError::api("missing_next_cursor"));
                }
                let mut out = Vec::new();
                let groups = match r.get("conversationMessagesList") {
                    None | Some(Value::Null) if !more => vec![],
                    Some(Value::Array(a)) => a.clone(),
                    _ => return Err(DtError::api("conversationMessagesList 不是数组")),
                };
                for g in groups {
                    let id = g
                        .get("openConversationId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| DtError::api("missing_conversation_id"))?;
                    let ty = match g.get("singleChat") {
                        Some(Value::Bool(true)) => "direct",
                        Some(Value::Bool(false)) => "group",
                        None | Some(Value::Null) => "unknown",
                        _ => return Err(DtError::api("malformed_conversation_type")),
                    };
                    let msgs = g
                        .get("messages")
                        .and_then(Value::as_array)
                        .filter(|a| !a.is_empty())
                        .ok_or_else(|| DtError::api("malformed_messages"))?;
                    let mut latest: Option<i64> = None;
                    for m in msgs {
                        let t = chatmsg::create_time(m)
                            .and_then(chatmsg::parse_time_ms)
                            .filter(|t| *t > 0)
                            .ok_or_else(|| DtError::api("invalid_message_time"))?;
                        if t >= sms && t < ems {
                            latest = Some(latest.map_or(t, |x| x.max(t)));
                        }
                    }
                    let Some(latest) = latest else { continue };
                    let name = chatmsg::first_string(
                        &g,
                        &["title", "conversationTitle", "conversationName", "name"],
                    );
                    out.push((id.to_string(), name, ty.to_string(), latest));
                }
                Ok((more, next, out))
            })();
            let (more, next, rows) = match staged {
                Ok(x) => x,
                Err(e) => {
                    page_err = Some(e);
                    break;
                }
            };
            if more && (next == "0" || seen.contains(&next)) {
                page_err = Some(DtError::api("invalid_pagination：nextCursor 停滞"));
                break;
            }
            for (id, name, ty, latest) in rows {
                match convs.iter_mut().find(|c| c.0 == id) {
                    Some(c) => {
                        if c.2 == "unknown" {
                            c.2 = ty;
                        } else if ty != "unknown" && c.2 != ty {
                            page_err = Some(DtError::api("conflicting_conversation_type"));
                        }
                        if latest > c.3 {
                            c.3 = latest;
                            if !name.is_empty() {
                                c.1 = name;
                            }
                        } else if c.1.is_empty() {
                            c.1 = name;
                        }
                    }
                    None => convs.push((id, name, ty, latest)),
                }
            }
            if page_err.is_some() {
                break;
            }
            pages += 1;
            if !more {
                exhausted = true;
                break;
            }
            seen.insert(next.clone());
            cursor = next;
        }
        if let Some(e) = &page_err {
            if pages == 0 {
                return Err(e.clone());
            }
        }
        convs.sort_by(|a, b| b.3.cmp(&a.3).then(a.0.cmp(&b.0)));
        let unknown = convs.iter().filter(|c| c.2 == "unknown").count();
        let rows: Vec<Value> = convs
            .iter()
            .map(|(id, name, ty, latest)| {
                json!({ "conversationId": id, "name": name, "nameKnown": !name.is_empty(), "type": ty,
                    "latestMessageTime": DateTime::from_timestamp_millis(*latest).unwrap().with_timezone(&tz).to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false) })
            })
            .collect();
        let mut p = Map::new();
        p.insert("start".into(), json!(start.with_timezone(&tz).to_rfc3339()));
        p.insert("end".into(), json!(end.with_timezone(&tz).to_rfc3339()));
        p.insert("rangeSemantics".into(), json!("[start,end)"));
        p.insert("count".into(), json!(rows.len()));
        p.insert("complete".into(), json!(initial == "0" && exhausted));
        p.insert("pagesFetched".into(), json!(pages));
        p.insert("pageSize".into(), json!(limit));
        p.insert("unknownTypeCount".into(), json!(unknown));
        p.insert("conversations".into(), Value::Array(rows));
        p.insert("endpointExhausted".into(), json!(exhausted));
        if !exhausted {
            p.insert("nextCursor".into(), json!(cursor));
        }
        let mut r = super::ok(p, "chat/search_messages_by_time_range");
        if let Some(e) = page_err {
            r.ok = false;
            r.error = Some(format!(
                "第 {} 页失败（已保留前面页的结果，可用 nextCursor 续读）：{e}",
                pages + 1
            ));
            if let Some(d) = r.data.as_mut() {
                d["failures"] = json!([{ "id": format!("page:{}", pages + 1), "error": e.to_string(), "failedCursor": cursor }]);
            }
        }
        Ok(r)
    }
}
