//! `chat +search-msg` 与 `chat +at-me`（dws `smart/search_msg.go`、`smart/at_me.go`）。

use crate::types::{ConversationKind, SortOrder};
use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde_json::{json, Map, Value};

use super::{failure, finish, ledger, page_delay, request_size, DownloadTo, PageLedger};
use crate::bot::{ApiResult, Client};
use crate::dingtalk::chatmsg::{self, project_message, stable_message_id};
use crate::dingtalk::{chat, resolver, DtError, DtResult};

/// `search_messages` 选项（对应 `chat +search-msg`）。
#[derive(Debug, Clone, Default)]
pub struct SearchMessagesOptions {
    /// 关键词
    pub query: Option<String>,
    /// 群名或 openConversationId，可多个
    pub groups: Vec<String>,
    /// 发送者姓名、userId 或 openDingTalkId，可多个
    pub senders: Vec<String>,
    /// @对象 userId / openDingTalkId
    pub at_ids: Vec<String>,
    /// 只搜 @我 的消息
    pub at_me: bool,
    /// 精确开始时间（RFC3339）
    pub start: Option<String>,
    /// 精确结束时间（RFC3339）
    pub end: Option<String>,
    /// 默认时间窗回溯天数（默认 7，1-3650）
    pub days: Option<u32>,
    /// 不附加默认时间范围
    pub all_time: bool,
    /// 每页 1-100（默认 100）
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    /// 自动翻页
    pub page_all: bool,
    /// 1-40（默认 20）
    pub page_limit: Option<u32>,
    /// 排序，默认 `Desc`
    pub order: Option<SortOrder>,
    /// 目前只支持 `file`
    pub message_type: Option<String>,
    /// 只搜群聊或单聊
    pub conversation_type: Option<ConversationKind>,
    pub only_robot: bool,
    /// 只返回有 reaction 的消息（需 page_all，不能与 no_enrich 同用）
    pub has_reactions: bool,
    /// 不用 `im/list_messages_by_ids` 补全详情
    pub no_enrich: bool,
    pub no_reactions: bool,
    pub with_threads: bool,
    pub download: DownloadTo,
}

/// `list_at_me_messages` 选项（对应 `chat +at-me`）。
#[derive(Debug, Clone, Default)]
pub struct AtMeOptions {
    /// 只看指定群（cid 或群名）
    pub group: Option<String>,
    /// 回溯天数 1-3650（默认 7）
    pub days: Option<u32>,
    /// 默认 50
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub page_all: bool,
    /// 默认 50，最大 500
    pub page_limit: Option<u32>,
    pub max_items: Option<u32>,
    pub page_delay_ms: Option<u64>,
    /// 不输出 reaction
    pub no_reactions: bool,
    pub download: DownloadTo,
}

fn search_sender(m: &Value) -> Value {
    for k in [
        "senderName",
        "sender_name",
        "senderNick",
        "fromName",
        "senderStaffName",
    ] {
        if let Some(Value::String(s)) = m.get(k) {
            if !s.is_empty() && s != "null" {
                return json!(s);
            }
        }
    }
    for k in ["sender", "from", "senderUser"] {
        if let Some(o) = m.get(k).filter(|v| v.is_object()) {
            let n =
                chatmsg::first_string(o, &["name", "nick", "userName", "staffName", "displayName"]);
            if !n.is_empty() {
                return json!(n);
            }
        }
    }
    for k in [
        "sender",
        "from",
        "senderUser",
        "senderId",
        "sender_id",
        "senderUserId",
        "senderStaffId",
        "openDingTalkId",
    ] {
        let s = m.get(k).map(chatmsg::scalar_string).unwrap_or_default();
        if !s.is_empty() && s != "null" {
            return json!(s);
        }
    }
    Value::Null
}

fn search_time(m: &Value) -> Value {
    chatmsg::first(
        m,
        &[
            "createTime",
            "sendTime",
            "gmtCreate",
            "time",
            "msgTime",
            "createAt",
        ],
    )
    .cloned()
    .unwrap_or(Value::Null)
}

fn project_search(m: &Value, reactions: bool, views: &HashMap<String, Value>) -> Value {
    let mut p = project_message(m, reactions);
    p["sender"] = search_sender(m);
    p["time"] = search_time(m);
    if let Some(Value::Array(f)) = m.get("forwardMessages") {
        p["forwarded"] = Value::Array(
            f.iter()
                .filter(|x| x.is_object())
                .map(|x| project_search(x, reactions, views))
                .collect(),
        );
    }
    if let Some(v) = views.get(&stable_message_id(m)) {
        p["thread"] = v.clone();
    }
    p
}

fn sender_of(m: &Value) -> String {
    chatmsg::sender_id(m)
        .map(|v| chatmsg::scalar_string(&v))
        .unwrap_or_default()
}

impl Client {
    /// 搜索消息（`im/search_messages`）。默认回溯 7 天，支持自动翻页、详情 / reaction / 话题补查、资源下载。
    pub async fn search_messages(&self, o: SearchMessagesOptions) -> ApiResult {
        match self.search_inner(o).await {
            Ok(r) => r,
            Err(e) => super::fail(e, "im/search_messages"),
        }
    }

    async fn search_inner(&self, o: SearchMessagesOptions) -> DtResult<ApiResult> {
        o.download.validate()?;
        let limit = o.limit.unwrap_or(100);
        if !(1..=100).contains(&limit) {
            return Err(DtError::validation("limit 必须在 1-100 之间"));
        }
        let page_limit = o.page_limit.unwrap_or(20) as usize;
        if !(1..=40).contains(&page_limit) {
            return Err(DtError::validation("page_limit 必须在 1-40 之间"));
        }
        let days = o.days.unwrap_or(7);
        if !(1..=3650).contains(&days) {
            return Err(DtError::validation("days 必须在 1-3650 之间"));
        }
        if o.all_time && (o.days.is_some() || o.start.is_some() || o.end.is_some()) {
            return Err(DtError::validation(
                "all_time 不能与 days / start / end 同用",
            ));
        }
        if o.message_type.as_deref().is_some_and(|t| t != "file") {
            return Err(DtError::validation("message_type 目前只支持 file"));
        }
        if o.has_reactions && (!o.page_all || o.no_enrich) {
            return Err(DtError::validation(
                "has_reactions 需要 page_all，且不能与 no_enrich 同用",
            ));
        }
        if o.with_threads && o.no_enrich {
            return Err(DtError::validation("with_threads 不能与 no_enrich 同用"));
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
        let has_filter = o.query.as_deref().is_some_and(|q| !q.trim().is_empty())
            || !o.groups.is_empty()
            || !o.senders.is_empty()
            || !o.at_ids.is_empty()
            || o.at_me
            || o.message_type.is_some()
            || o.only_robot
            || o.conversation_type.is_some()
            || o.has_reactions;
        if !has_filter {
            return Err(DtError::validation(
                "至少需要一个过滤条件（关键词、群、发送人、@ 等）",
            ));
        }

        let mut params = Map::new();
        params.insert("limit".into(), json!(limit));
        if let Some(q) = o.query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            params.insert("keyword".into(), json!(q));
        }
        let mut cids: Vec<String> = Vec::new();
        let mut resolved_chats = Vec::new();
        for g in &o.groups {
            let g = g.trim();
            if g.is_empty() {
                continue;
            }
            let id = if g.to_lowercase().starts_with("cid") {
                g.to_string()
            } else {
                let c = resolver::resolve_chat(self.caller(), g).await?;
                resolved_chats.push(json!({ "query": g, "openConversationId": c.open_conversation_id, "name": c.name }));
                c.open_conversation_id
            };
            if !cids.contains(&id) {
                cids.push(id);
            }
        }
        let mut sender_ids: HashSet<String> = HashSet::new();
        let mut resolved_senders = Vec::new();
        let mut unverified = Vec::new();
        let (mut su, mut so) = (Vec::new(), Vec::new());
        for s in &o.senders {
            let (u, mt) = resolver::resolve_sender(self.caller(), s).await?;
            if mt == "unverified_user_id" {
                unverified.push(s.clone());
            }
            if !u.open_dingtalk_id.is_empty() {
                so.push(u.open_dingtalk_id.clone());
            } else {
                su.push(u.user_id.clone());
            }
            sender_ids.extend(
                [u.user_id.clone(), u.open_dingtalk_id.clone()]
                    .into_iter()
                    .filter(|x| !x.is_empty()),
            );
            resolved_senders.push(json!({ "query": s, "matchType": mt, "selected": { "userId": u.user_id, "openDingTalkId": u.open_dingtalk_id, "name": u.name } }));
        }
        if !su.is_empty() {
            params.insert("senderUserIds".into(), json!(su));
        }
        if !so.is_empty() {
            // 服务端字段名就是 "Tak"
            params.insert("senderOpenDingTakIds".into(), json!(so));
        }
        let (au, ao): (Vec<String>, Vec<String>) = o
            .at_ids
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .partition(|s| !resolver::looks_like_open_dingtalk_id(s));
        if !au.is_empty() {
            params.insert("atUserIds".into(), json!(au));
        }
        if !ao.is_empty() {
            params.insert("atOpenDingTakIds".into(), json!(ao));
        }
        if o.at_me {
            params.insert("atMe".into(), json!(true));
        }
        if let Some(t) = &o.message_type {
            params.insert("messageType".into(), json!(t));
        }
        if o.only_robot {
            params.insert("onlyRobotMessages".into(), json!(true));
        }
        let conv_kind = match o.conversation_type.map(ConversationKind::as_str) {
            None => None,
            Some("group" | "group_chat") => Some("group_chat"),
            Some("p2p" | "direct" | "single_chat") => Some("single_chat"),
            Some(x) => {
                return Err(DtError::validation(format!(
                    "conversation_type 只能是 group 或 p2p，收到 {x}"
                )))
            }
        };
        if let Some(k) = conv_kind {
            params.insert("searchConvType".into(), json!(k));
        }
        let mut query_range = Map::new();
        query_range.insert("order".into(), json!(if asc { "asc" } else { "desc" }));
        query_range.insert("semantics".into(), json!("[start,end)"));
        let coverage;
        if o.start.is_some() || o.end.is_some() {
            if let Some(s) = &o.start {
                let t = chat::parse_user_time(s)?;
                params.insert("startTime".into(), json!(t.timestamp_millis()));
                query_range.insert("startTime".into(), json!(t.to_rfc3339()));
            }
            if let Some(e) = &o.end {
                let t = chat::parse_user_time(e)?;
                params.insert("endTime".into(), json!(t.timestamp_millis()));
                query_range.insert("endTime".into(), json!(t.to_rfc3339()));
            }
            coverage = json!({ "source": "explicit_range", "allHistory": false });
        } else if !o.all_time {
            let now = Utc::now();
            let s = now - chrono::Duration::days(i64::from(days));
            params.insert("startTime".into(), json!(s.timestamp_millis()));
            params.insert("endTime".into(), json!(now.timestamp_millis()));
            query_range.insert("startTime".into(), json!(s.to_rfc3339()));
            query_range.insert("endTime".into(), json!(now.to_rfc3339()));
            coverage = json!({ "source": if o.days.is_some() { "explicit_days" } else { "implicit_default" }, "allHistory": false, "days": days });
        } else {
            coverage = json!({ "source": "server_default", "allHistory": false });
        }

        // 指定群：先校验群可访问，再全局扫描 + 本地过滤（与 dws 相同）
        let scoped = !cids.is_empty();
        for c in &cids {
            self.caller()
                .call(
                    "chat",
                    "get_conversation_info",
                    json!({ "openConversationId": c }),
                )
                .await?;
        }
        let scan_all = o.page_all || scoped || o.page_limit.is_some();
        let pages = if scan_all { page_limit } else { 1 };
        let mut cursor = o
            .cursor
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| "0".into());
        let mut seen_cursors = HashSet::from([cursor.clone()]);
        let mut seen_ids = HashSet::new();
        let mut l = PageLedger::default();
        let mut raw: Vec<Value> = Vec::new();
        let mut next_cursor = String::new();
        while l.pages < pages {
            params.insert("cursor".into(), json!(cursor));
            let data = match self
                .caller()
                .call("im", "search_messages", Value::Object(params.clone()))
                .await
            {
                Ok(d) => d,
                Err(e) if l.pages == 0 => return Err(e),
                Err(e) => {
                    l.stop("read_failure", Some(json!({ "stage": "search-page", "cursor": cursor, "error": e.to_string() })));
                    break;
                }
            };
            l.pages += 1;
            let mut items = chatmsg::search_items(&data);
            if items.iter().any(|m| stable_message_id(m).is_empty()) {
                return Err(DtError::api("搜索项缺少消息身份"));
            }
            if scoped {
                if items.iter().any(|m| chatmsg::conversation_id(m).is_none()) {
                    return Err(DtError::api("搜索结果缺少会话 ID，无法确认是否在指定群内"));
                }
                items.retain(|m| {
                    cids.contains(
                        &chatmsg::conversation_id(m)
                            .map(chatmsg::scalar_string)
                            .unwrap_or_default(),
                    )
                });
            }
            raw.extend(chatmsg::dedupe_by_id(&mut seen_ids, items));
            let pg = chatmsg::pagination(&data);
            let cur = chatmsg::cursor_string(&pg.next_cursor);
            let Some(has_more) = pg.has_more else {
                l.pagination_known = false;
                if let Some(c) = cur.filter(|c| !seen_cursors.contains(c)) {
                    l.has_more = true;
                    next_cursor = c;
                }
                l.stop("pagination_error", Some(json!({ "stage": "search-pagination", "error": "下层未返回可靠的 hasMore" })));
                break;
            };
            l.has_more = has_more;
            if !has_more {
                l.complete = true;
                l.stop("source_complete", None);
                break;
            }
            let Some(c) = cur.filter(|c| !seen_cursors.contains(c)) else {
                l.stop("pagination_error", Some(json!({ "stage": "search-pagination", "error": "hasMore=true 但 nextCursor 缺失或停滞" })));
                break;
            };
            next_cursor = c.clone();
            if !scan_all {
                l.stop("single_page", None);
                break;
            }
            seen_cursors.insert(c.clone());
            cursor = c;
        }
        if scan_all {
            l.after_loop(pages);
        }

        // 详情补查
        let mut enriched = 0usize;
        if !o.no_enrich && !raw.is_empty() {
            let ids: Vec<String> = raw.iter().map(stable_message_id).collect();
            let mut details: HashMap<String, Value> = HashMap::new();
            // 各批互不依赖：并发请求，结果按批次顺序处理（缺失判断依赖之前批次的结果）
            let chunks: Vec<&[String]> = ids.chunks(50).collect();
            let results: Vec<_> = {
                use futures_util::StreamExt;
                futures_util::stream::iter(chunks.iter().map(|chunk| {
                    self.caller()
                        .call("im", "list_messages_by_ids", json!({ "openMsgIds": chunk }))
                }))
                .buffered(4)
                .collect()
                .await
            };
            for (chunk, res) in chunks.iter().zip(results) {
                match res {
                    Ok(d) => {
                        for m in chatmsg::search_items(&d) {
                            details.insert(stable_message_id(&m), m);
                        }
                        let missing: Vec<&String> = chunk.iter().filter(|i| !details.contains_key(*i)).collect();
                        if !missing.is_empty() {
                            l.failures.push(json!({ "stage": "message-enrichment", "missingMessageIds": missing, "error": "mget 未返回全部请求消息" }));
                        }
                    }
                    Err(e) => l.failures.push(json!({ "stage": "message-enrichment", "messageIds": chunk, "error": e.to_string() })),
                }
            }
            for r in raw.iter_mut() {
                if let (Some(d), Some(o)) = (details.get(&stable_message_id(r)), r.as_object_mut())
                {
                    for (k, v) in d.as_object().cloned().unwrap_or_default() {
                        o.insert(k, v);
                    }
                    enriched += 1;
                }
            }
            if !l.failures.is_empty()
                && ["source_complete", "single_page", "page_limit"]
                    .contains(&l.stop_reason.as_str())
            {
                l.stop_reason = "enrichment_failure".into();
            }
        }
        if scoped
            && raw.iter().any(|m| {
                !cids.contains(
                    &chatmsg::conversation_id(m)
                        .map(chatmsg::scalar_string)
                        .unwrap_or_default(),
                )
            })
        {
            return Err(DtError::api("搜索结果超出指定群范围"));
        }
        let mut extra = Map::new();
        if !sender_ids.is_empty() {
            if raw.iter().any(|m| sender_of(m).is_empty()) {
                return Err(DtError::api(
                    "部分搜索结果缺少发送人 ID，无法确认发送人范围",
                ));
            }
            raw.retain(|m| sender_ids.contains(&sender_of(m)));
            let mut scope = json!({ "targetsResolved": true, "filterApplied": true, "filterMode": "server_and_client", "resultsWithinScope": true });
            if !unverified.is_empty() {
                scope["status"] = json!("identity_unverified");
                scope["unverifiedInputs"] = json!(unverified);
                extra.insert("warnings".into(), json!([{ "kind": "sender_identity_unverified", "inputs": unverified, "message": "通讯录未能确认这些发送人，按 userId 原样过滤" }]));
                l.complete = false;
                if l.stop_reason == "source_complete" {
                    l.stop_reason = "identity_unverified".into();
                }
            }
            extra.insert("senderScope".into(), scope);
        }
        if o.has_reactions {
            let src = raw.len();
            raw.retain(|m| chatmsg::reactions(m).is_some());
            extra.insert("reactionFilter".into(), json!({ "predicate": "present", "sourceCount": src, "matchedCount": raw.len(), "evidence": "message_detail_enrichment" }));
        }
        if o.message_type.as_deref() == Some("file") {
            let ok = raw.iter().all(|m| {
                chatmsg::resources(m)
                    .iter()
                    .any(|r| r["contentType"] == "file" || r["type"] == "fileId")
            });
            if !ok {
                return Err(DtError::api("部分结果无法确认是文件消息"));
            }
        }
        if let Some(k) = conv_kind {
            if raw
                .iter()
                .any(|m| !m.get("singleChat").is_some_and(Value::is_boolean))
            {
                return Err(DtError::api("部分结果缺少 singleChat，无法确认会话类型"));
            }
            raw.retain(|m| m["singleChat"].as_bool() == Some(k == "single_chat"));
        }
        let mut views = HashMap::new();
        if o.with_threads {
            let (lg, v, _) =
                chatmsg::enrich_details(self.caller(), &mut raw, false, o.no_reactions).await;
            if lg["complete"] == false {
                l.complete = false;
            }
            l.failures
                .extend(lg["failures"].as_array().cloned().unwrap_or_default());
            extra.insert("enrichment".into(), lg);
            views = v;
        } else if !o.no_reactions && !raw.is_empty() {
            let (_, f) = chatmsg::enrich_reactions(self.caller(), &mut raw).await;
            if !f.is_empty() {
                l.complete = false;
                l.failures.extend(f);
            }
        }
        chatmsg::sort_by_create_time(&mut raw, asc);
        let rows: Vec<Value> = raw
            .iter()
            .map(|m| project_search(m, !o.no_reactions, &views))
            .collect();
        let mut p = chatmsg::new_list_payload(rows);
        ledger(&mut p, &l);
        p.insert("enrichedCount".into(), json!(enriched));
        p.insert(
            "nextCursor".into(),
            json!(if l.has_more {
                next_cursor.clone()
            } else {
                String::new()
            }),
        );
        p.insert("queryRange".into(), Value::Object(query_range));
        p.insert("timeCoverage".into(), coverage);
        p.insert(
            "conclusionGuard".into(),
            json!({ "absenceWithinQueryRangeAllowed": p["complete"], "absenceAcrossAllHistoryAllowed": false, "allHistoryCountAllowed": false }),
        );
        if !resolved_chats.is_empty() || !resolved_senders.is_empty() {
            p.insert(
                "resolvedFilters".into(),
                json!({ "chats": resolved_chats, "senders": resolved_senders }),
            );
        }
        if scoped {
            p.insert(
                "scope".into(),
                json!({ "requestedConversationIds": cids, "targetsValidated": true, "filterApplied": true, "filterMode": "client", "resultsWithinScope": true, "sourceComplete": l.pagination_known && !l.has_more }),
            );
        }
        for (k, v) in extra {
            p.insert(k, v);
        }
        self.maybe_download(&mut p, &raw, "", &o.download).await;
        Ok(finish(p, "im/search_messages"))
    }

    /// 最近 @我 的消息（`chat/search_at_me_message`），默认 7 天，支持自动翻页与条数上限。
    pub async fn list_at_me_messages(&self, o: AtMeOptions) -> ApiResult {
        match self.at_me_inner(o).await {
            Ok(r) => r,
            Err(e) => super::fail(e, "chat/search_at_me_message"),
        }
    }

    async fn at_me_inner(&self, o: AtMeOptions) -> DtResult<ApiResult> {
        o.download.validate()?;
        let days = o.days.unwrap_or(7);
        if !(1..=3650).contains(&days) {
            return Err(DtError::validation("days 必须在 1-3650 之间"));
        }
        let limit = u64::from(o.limit.unwrap_or(50));
        if limit == 0 {
            return Err(DtError::validation("limit 必须大于 0"));
        }
        let page_limit = o.page_limit.unwrap_or(50) as usize;
        if !(1..=500).contains(&page_limit) {
            return Err(DtError::validation("page_limit 必须在 1-500 之间"));
        }
        let now = Utc::now();
        let mut params = Map::new();
        params.insert(
            "startTime".into(),
            json!((now - chrono::Duration::days(i64::from(days))).timestamp_millis()),
        );
        params.insert("endTime".into(), json!(now.timestamp_millis()));
        params.insert("limit".into(), json!(limit));
        let mut cursor = o
            .cursor
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| "0".into());
        params.insert("cursor".into(), json!(cursor));
        let mut gid = String::new();
        if let Some(g) = o.group.as_deref().filter(|g| !g.trim().is_empty()) {
            gid = resolver::resolve_chat(self.caller(), g)
                .await?
                .open_conversation_id;
            params.insert("openConversationId".into(), json!(gid));
        }
        let max = o.max_items.map(u64::from).unwrap_or(0);
        let pages = if o.page_all { page_limit } else { 1 };
        let mut l = PageLedger::default();
        let mut raw = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut seen_cursors = HashSet::from([cursor.clone()]);
        let mut next_cursor = String::new();
        if !o.page_all {
            l.pagination_known = false;
        }
        while l.pages < pages {
            page_delay(o.page_delay_ms.unwrap_or(0), l.pages).await;
            params.insert(
                "limit".into(),
                json!(request_size(limit, max, raw.len() as u64)),
            );
            params.insert("cursor".into(), json!(cursor));
            let data = match self
                .caller()
                .call(
                    "chat",
                    "search_at_me_message",
                    Value::Object(params.clone()),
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
            let mut overflow = false;
            for r in chatmsg::dedupe_by_id(&mut seen_ids, chatmsg::search_items(&data)) {
                if max > 0 && raw.len() as u64 >= max {
                    overflow = true;
                    l.truncated_result = true;
                    continue;
                }
                raw.push(r);
            }
            let pg = chatmsg::pagination(&data);
            if !o.page_all {
                l.has_more = pg.has_more.unwrap_or(false);
                l.complete = pg.has_more == Some(false);
                next_cursor = pg
                    .next_cursor
                    .as_ref()
                    .map(chatmsg::scalar_string)
                    .unwrap_or_default();
                l.stop(
                    if l.complete {
                        "source_complete"
                    } else {
                        "single_page"
                    },
                    None,
                );
                break;
            }
            let Some(has_more) = pg.has_more else {
                l.pagination_known = false;
                l.stop(
                    "pagination_error",
                    Some(failure(l.pages, "pagination", "下层未返回可靠的 hasMore")),
                );
                break;
            };
            l.has_more = has_more;
            if overflow {
                l.has_more = true;
                next_cursor.clear();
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
                l.stop("source_complete", None);
                break;
            }
            let Some(c) =
                chatmsg::cursor_string(&pg.next_cursor).filter(|c| !seen_cursors.contains(c))
            else {
                l.stop(
                    "pagination_error",
                    Some(failure(
                        l.pages,
                        "pagination",
                        "hasMore=true 但 nextCursor 缺失或停滞",
                    )),
                );
                break;
            };
            seen_cursors.insert(c.clone());
            next_cursor = c.clone();
            cursor = c;
            if max > 0 && raw.len() as u64 >= max {
                l.truncated_result = true;
                l.stop("result_limit", None);
                break;
            }
        }
        if o.page_all {
            l.after_loop(pages);
        }
        let rows: Vec<Value> = raw
            .iter()
            .map(|m| {
                let mut p = project_search(m, !o.no_reactions, &HashMap::new());
                if let Some(o) = p.as_object_mut() {
                    o.remove("senderId");
                    o.remove("senderType");
                    o.remove("createTime");
                }
                let name = chatmsg::first_string(
                    m,
                    &[
                        "conversationTitle",
                        "chatTitle",
                        "groupName",
                        "conversationName",
                        "title",
                    ],
                );
                let cid = chatmsg::first_string(
                    m,
                    &[
                        "openConversationId",
                        "conversationId",
                        "conversation_id",
                        "cid",
                        "chatId",
                    ],
                );
                p["conversation"] = json!({ "name": name, "openConversationId": cid });
                p
            })
            .collect();
        let mut p = chatmsg::new_list_payload(rows.clone());
        p.insert("items".into(), Value::Array(rows));
        ledger(&mut p, &l);
        if l.has_more && !next_cursor.is_empty() {
            p.insert("nextCursor".into(), json!(next_cursor));
        }
        if !o.page_all {
            p.insert("paginationKnown".into(), json!(false));
        }
        if o.download.download_resources {
            let ledger = crate::dingtalk::files::download_message_resources(
                self.caller(),
                &self.options().cwd,
                &raw,
                &gid,
                o.download.output_dir.as_deref().unwrap_or("./downloads"),
                o.download.overwrite,
                self.options().dry_run,
            )
            .await;
            p.insert("resourceDownloads".into(), ledger);
        }
        Ok(finish(p, "chat/search_at_me_message"))
    }
}
