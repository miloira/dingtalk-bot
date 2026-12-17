//! 会话、群、收藏、事件订阅等操作（原生 MCP 调用）。消息读取在 [`crate::history`]，发送扩展在 [`crate::send`]。
//!
//! 读操作走 [`DingTalkBot::read`]（不受 dry_run 影响）；写操作走 [`DingTalkBot::write`]（受 dry_run 控制）。
//! 返回值都是 [`ApiResult`]，业务数据在 `data`。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, Target, WriteMeta};
use crate::dingtalk::chat::{self, ResolvedTarget};
use crate::dingtalk::chatmsg;
use crate::dingtalk::event::EventClient;
use crate::dingtalk::registry::{Def, DEFINITIONS};
use crate::dingtalk::resolver::{self, Need};
use crate::dingtalk::{DtError, DtResult};
use crate::guards::StrList;
use crate::history::{finish, ledger, page_delay, request_size, PageLedger};

/// `chat +unread-chats`
#[derive(Debug, Clone, Default)]
pub struct UnreadChatsOptions {
    /// 返回条数，> 0
    pub count: Option<u32>,
    pub exclude_muted: bool,
}

/// `chat +chat-list`
#[derive(Debug, Clone, Default)]
pub struct ChatListOptions {
    /// `group` 和 / 或 `p2p`，省略只返回群聊
    pub types: Vec<String>,
    pub exclude_muted: bool,
    /// 每页 1-100（默认 20）
    pub page_size: Option<u32>,
    pub page_token: Option<u64>,
    pub page_all: bool,
    /// 默认 50，最大 500
    pub page_limit: Option<u32>,
    pub page_delay_ms: Option<u64>,
    /// `create_time`（升序）| `active_time`（最近消息降序）
    pub sort: Option<String>,
}

/// `chat +my-groups`
#[derive(Debug, Clone, Default)]
pub struct MyGroupsOptions {
    /// 按群类型本地过滤（与服务端 groupType 原值比较，忽略大小写）
    pub group_type: Option<String>,
    /// 每页 1-200（默认 200）
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub page_all: bool,
    /// 默认 50，最大 500
    pub page_limit: Option<u32>,
    /// 最多返回条数（仅 page_all）
    pub max_items: Option<u32>,
    pub page_delay_ms: Option<u64>,
}

/// `chat +chat-members-list`
#[derive(Debug, Clone, Default)]
pub struct ChatMembersOptions {
    /// `user` / `bot`，省略同时返回
    pub member_types: Vec<String>,
    pub cursor: Option<String>,
    /// 只读一页用户成员
    pub single_page: bool,
    /// 自动翻页上限（默认 50）
    pub page_limit: Option<u32>,
}

/// `chat +conversation-list-top`
#[derive(Debug, Clone, Default)]
pub struct TopConversationsOptions {
    /// `all`（默认）| `group` | `direct`，本地过滤
    pub conversation_type: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<u64>,
    pub exclude_muted: bool,
    /// 跳过会话详情补查
    pub no_detail: bool,
}

/// `chat +chat-create`
#[derive(Debug, Clone, Default)]
pub struct ChatCreateOptions {
    /// 群名，省略由服务端生成
    pub name: Option<String>,
    /// 初始成员 userId 或 openDingTalkId
    pub users: Vec<String>,
    /// 按姓名唯一解析的初始成员
    pub member_query: Vec<String>,
    pub owner_open_dingtalk_id: Option<String>,
    pub owner_query: Option<String>,
    /// 创建为话题群
    pub thread: bool,
    /// `INTERNAL`（默认）| `EXTERNAL` | `NORMAL`
    pub group_type: Option<String>,
    /// 建群后添加的机器人 robotCode，最多 10 个
    pub bots: Vec<String>,
}

/// `event list`
#[derive(Debug, Clone, Default)]
pub struct EventListOptions {
    /// im | oa | yida | voip | todo | card | contact | minutes | calendar | meeting | drive | aitable | appEvent
    pub category: Option<String>,
    pub enabled_only: bool,
    pub include_pending: bool,
    /// 按 eventKey 精确匹配（忽略大小写）
    pub keyword: Option<String>,
    /// 自建应用事件的生产方 unifiedAppId
    pub producer_app_id: Option<String>,
}

/// `event status`
#[derive(Debug, Clone, Default)]
pub struct EventStatusOptions {
    /// event_key 过滤
    pub event: Option<String>,
    /// `active`（默认）| `paused` | `error` | `deleted` | `all`
    pub status: Option<String>,
    pub subscribe_id: Option<String>,
}

fn unique(v: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in v {
        let s = s.trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// 会话类型：`singleChat` 布尔 / 字符串 / 数字，或 `conversationType|type`。
fn conv_type(r: &Value) -> Option<&'static str> {
    for k in ["singleChat", "single_chat", "isSingleChat"] {
        match r.get(k) {
            Some(Value::Bool(b)) => return Some(if *b { "direct" } else { "group" }),
            Some(Value::String(s)) if s == "true" || s == "1" => return Some("direct"),
            Some(Value::String(s)) if s == "false" || s == "0" => return Some("group"),
            Some(Value::Number(n)) if n.as_i64() == Some(1) => return Some("direct"),
            Some(Value::Number(n)) if n.as_i64() == Some(0) => return Some("group"),
            _ => {}
        }
    }
    let t = chatmsg::first_string(r, &["conversationType", "type"]).to_lowercase();
    match t.as_str() {
        "group" | "groupchat" | "group_chat" => Some("group"),
        "direct" | "single" | "singlechat" | "single_chat" | "p2p" => Some("direct"),
        _ => None,
    }
}

fn conv_list(data: &Value, keys: &[&str]) -> Vec<Value> {
    let unwrap = |a: &Vec<Value>| -> Vec<Value> {
        match a.first() {
            Some(Value::Array(inner)) => inner.clone(),
            _ => a.clone(),
        }
    };
    for k in keys {
        match data.get(*k) {
            Some(Value::Array(a)) => return unwrap(a),
            Some(o @ Value::Object(_)) => {
                for k2 in keys {
                    if let Some(Value::Array(a)) = o.get(*k2) {
                        return unwrap(a);
                    }
                }
            }
            _ => {}
        }
    }
    vec![]
}

fn def_json(d: &Def) -> Value {
    let mut m = Map::new();
    m.insert("event_key".into(), json!(d.key));
    m.insert("display_name".into(), json!(d.name));
    m.insert("description".into(), json!(d.desc));
    m.insert("category".into(), json!(d.category));
    m.insert("rule_type".into(), json!(d.rule));
    m.insert("status".into(), json!(d.status));
    m.insert(
        "required_params".into(),
        if d.required.is_empty() {
            Value::Null
        } else {
            json!(d.required)
        },
    );
    if d.target_uid {
        m.insert("constraints".into(), json!({ "require_one_of": [["user", "open-dingtalk-id"]], "mutually_exclusive": [["user", "open-dingtalk-id"]] }));
    }
    m.insert("auth".into(), json!({ "identity": "user" }));
    Value::Object(m)
}

impl DingTalkBot {
    fn fail(e: DtError) -> ApiResult {
        ApiResult::err(&e)
    }

    /* ---------------- 会话 ---------------- */

    /// 有未读消息的会话（`chat/unread_message_conversation_list`）。只读，不改变已读状态。
    pub async fn unread_chats(&self, o: UnreadChatsOptions) -> ApiResult {
        let mut a = Map::new();
        if let Some(c) = o.count.filter(|c| *c > 0) {
            a.insert("count".into(), json!(c));
        }
        if o.exclude_muted {
            a.insert("excludeMuted".into(), json!(true));
        }
        let mut r = self
            .read("chat", "unread_message_conversation_list", Value::Object(a))
            .await;
        if let Some(d) = r.data.as_ref() {
            let rows = conv_list(
                d,
                &[
                    "conversations",
                    "result",
                    "data",
                    "list",
                    "items",
                    "conversationList",
                ],
            );
            if !rows.is_empty() {
                let conv: Vec<Value> = rows
                    .iter()
                    .map(|c| {
                        let mut o = Map::new();
                        o.insert(
                            "name".into(),
                            json!(chatmsg::first_string(
                                c,
                                &["name", "title", "conversationName", "groupName"]
                            )),
                        );
                        o.insert(
                            "conversationId".into(),
                            json!(chatmsg::first_string(
                                c,
                                &["openConversationId", "conversationId", "cid", "id"]
                            )),
                        );
                        if let Some(u) =
                            chatmsg::first(c, &["unreadCount", "unread", "unreadPoint", "redPoint"])
                        {
                            o.insert("unread".into(), u.clone());
                        }
                        Value::Object(o)
                    })
                    .collect();
                r.data = Some(json!({ "conversations": conv, "raw": d }));
            }
        }
        r
    }

    /// 我加入的会话（`im/list_all_conversations`），默认只返回群聊；支持自动翻页、类型过滤、排序。
    pub async fn chat_list(&self, o: ChatListOptions) -> ApiResult {
        match self.chat_list_inner(o).await {
            Ok(r) => r,
            Err(e) => Self::fail(e),
        }
    }

    async fn chat_list_inner(&self, o: ChatListOptions) -> DtResult<ApiResult> {
        let mut types = unique(o.types.iter().map(|t| t.to_lowercase()));
        if types.is_empty() {
            types = vec!["group".into()];
        }
        if types.iter().any(|t| t != "group" && t != "p2p") {
            return Err(DtError::validation("types 只能是 group / p2p"));
        }
        if let Some(s) = &o.sort {
            if s != "create_time" && s != "active_time" {
                return Err(DtError::validation("sort 只能是 create_time / active_time"));
            }
        }
        let mut size = u64::from(o.page_size.unwrap_or(20));
        if !(1..=100).contains(&size) {
            return Err(DtError::validation("page_size 必须在 1-100 之间"));
        }
        let page_limit = o.page_limit.unwrap_or(50) as usize;
        if !(1..=500).contains(&page_limit) {
            return Err(DtError::validation("page_limit 必须在 1-500 之间"));
        }
        let pages = if o.page_all { page_limit } else { 1 };
        let start = o.page_token.unwrap_or(0);
        let mut cursor = start;
        let mut seen_c = HashSet::from([cursor]);
        let mut seen = HashSet::new();
        let mut rows: Vec<Value> = Vec::new();
        let mut l = PageLedger::default();
        let mut probe = false;
        let mut evidence: Option<&str> = None;
        let requested = size;
        while l.pages < pages {
            page_delay(o.page_delay_ms.unwrap_or(0), l.pages).await;
            let mut a = Map::new();
            a.insert("limit".into(), json!(size));
            if cursor > 0 {
                a.insert("cursor".into(), json!(cursor));
            }
            if o.exclude_muted {
                a.insert("excludeMuted".into(), json!(true));
            }
            let data = match self
                .caller()
                .call("im", "list_all_conversations", Value::Object(a))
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
            let page = conv_list(
                &data,
                &[
                    "conversationList",
                    "conversations",
                    "result",
                    "data",
                    "list",
                    "items",
                ],
            );
            let n = page.len() as u64;
            for r in page {
                let mut p = Map::new();
                for k in [
                    "createAt",
                    "lastMsgCreateAt",
                    "memberCount",
                    "notificationOff",
                    "unreadPoint",
                    "channel",
                    "groupType",
                    "ownerOpenDingtalkId",
                ] {
                    if let Some(v) = r.get(k) {
                        p.insert(k.into(), v.clone());
                    }
                }
                if let Some(v) = ["openConversationId", "conversationId", "id"]
                    .iter()
                    .find_map(|k| r.get(*k))
                {
                    p.insert("openConversationId".into(), v.clone());
                }
                if let Some(v) = chatmsg::first(&r, &["conversationName", "name", "title"]) {
                    p.insert("name".into(), v.clone());
                }
                if let Some(t) = conv_type(&r) {
                    p.insert("conversationType".into(), json!(t));
                    p.insert(
                        "chatMode".into(),
                        json!(if t == "direct" { "p2p" } else { "group" }),
                    );
                }
                if let Some(v) = chatmsg::first(&r, &["ownerUserId", "ownerId", "owner"]) {
                    p.insert("ownerUserId".into(), v.clone());
                }
                if p.is_empty() {
                    continue;
                }
                let id = p
                    .get("openConversationId")
                    .map(chatmsg::scalar_string)
                    .unwrap_or_default();
                if !id.is_empty() && !seen.insert(id) {
                    continue;
                }
                rows.push(Value::Object(p));
            }
            // 元组形态 [list, nextCursor, hasMore]
            let tuple = ["result", "data"].iter().find_map(|k| {
                data.get(*k)
                    .and_then(Value::as_array)
                    .filter(|a| a.first().is_some_and(Value::is_array))
            });
            let (has_more, next) = match tuple {
                Some(t) => (t.get(2).and_then(Value::as_bool), t.get(1).cloned()),
                None => {
                    let pg = chatmsg::pagination(&data);
                    (pg.has_more, pg.next_cursor)
                }
            };
            let nc: Option<u64> = match &next {
                None | Some(Value::Null) => Some(0),
                Some(v) => match chatmsg::scalar_string(v).as_str() {
                    "" | "0" => Some(0),
                    s => s.parse().ok(),
                },
            };
            let has_more = match has_more {
                Some(h) => h,
                None if nc.is_some_and(|c| c > 0) => true,
                None if n < size => {
                    l.pagination_known = false;
                    l.complete = true;
                    l.stop("legacy_short_page", None);
                    break;
                }
                None => {
                    l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "会话列表返回满页结果但缺少 hasMore/nextCursor" })));
                    break;
                }
            };
            l.has_more = has_more;
            if !has_more {
                let full_no_cursor =
                    n >= size && nc.unwrap_or(0) == 0 && (l.pages == 1 || (probe && l.pages == 2));
                if full_no_cursor {
                    l.pagination_known = false;
                    if o.page_all && start == 0 && !probe && size < 100 && l.pages < pages {
                        probe = true;
                        size = 100;
                        cursor = start;
                        continue;
                    }
                    if !o.page_all {
                        l.stop("single_page_full_untrusted", None);
                        break;
                    }
                    l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "会话列表在最大窗口仍返回满页且没有可用 nextCursor" })));
                    break;
                }
                l.complete = true;
                if probe {
                    l.pagination_known = false;
                    evidence = Some("max_window_short_page");
                    l.stop("max_window_short_page", None);
                } else {
                    evidence = Some("backend_has_more_false_short_page");
                    l.stop("source_complete", None);
                }
                break;
            }
            let Some(c) = nc.filter(|c| *c > 0 && !seen_c.contains(c)) else {
                l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "nextCursor 缺失、无效或未前进" })));
                break;
            };
            if !o.page_all {
                l.stop("single_page", None);
                cursor = c;
                break;
            }
            seen_c.insert(c);
            cursor = c;
        }
        if o.page_all {
            l.after_loop(pages);
        }
        rows.retain(
            |r| match r.get("conversationType").and_then(Value::as_str) {
                Some("direct") => types.iter().any(|t| t == "p2p"),
                Some("group") => types.iter().any(|t| t == "group"),
                _ => false,
            },
        );
        if let Some(s) = &o.sort {
            let (key, desc) = if s == "create_time" {
                ("createAt", false)
            } else {
                ("lastMsgCreateAt", true)
            };
            let mut keyed = Vec::new();
            for r in rows {
                let ms = r
                    .get(key)
                    .and_then(chatmsg::parse_time_ms)
                    .ok_or_else(|| DtError::api(format!("会话缺少可排序的 {key}")))?;
                keyed.push((ms, r));
            }
            keyed.sort_by(|a, b| {
                let o = if desc { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) };
                o.then_with(|| {
                    chatmsg::scalar_string(&a.1["openConversationId"])
                        .cmp(&chatmsg::scalar_string(&b.1["openConversationId"]))
                })
            });
            rows = keyed.into_iter().map(|x| x.1).collect();
        }
        let mut p = Map::new();
        p.insert("sortScope".into(), json!("returned_items"));
        p.insert("count".into(), json!(rows.len()));
        p.insert("chats".into(), Value::Array(rows));
        p.insert("requestedTypes".into(), json!(types));
        ledger(&mut p, &l);
        p.insert(
            "nextCursor".into(),
            json!(if l.has_more { cursor } else { 0 }),
        );
        p.insert("requestedPageSize".into(), json!(requested));
        p.insert("effectivePageSize".into(), json!(size));
        if let Some(e) = evidence {
            p.insert("completionEvidence".into(), json!(e));
        }
        if o.exclude_muted {
            p.insert("filter".into(), json!({ "excludeMuted": true }));
        }
        Ok(finish(p, "im/list_all_conversations"))
    }

    /// 我加入的群（`im/list_my_groups_pagination`），投影成会话 ID / 名称 / 群主 / 人数 / 类型。
    pub async fn my_groups(&self, o: MyGroupsOptions) -> ApiResult {
        match self.my_groups_inner(o).await {
            Ok(r) => r,
            Err(e) => Self::fail(e),
        }
    }

    async fn my_groups_inner(&self, o: MyGroupsOptions) -> DtResult<ApiResult> {
        let limit = u64::from(o.limit.unwrap_or(200));
        if !(1..=200).contains(&limit) {
            return Err(DtError::validation("limit 必须在 1-200 之间"));
        }
        let page_limit = o.page_limit.unwrap_or(50) as usize;
        if !(1..=500).contains(&page_limit) {
            return Err(DtError::validation("page_limit 必须在 1-500 之间"));
        }
        if !o.page_all && (o.max_items.is_some() || o.page_delay_ms.is_some()) {
            return Err(DtError::validation(
                "max_items / page_delay_ms 只能和 page_all 一起使用",
            ));
        }
        let filter = o
            .group_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let project = |r: &Value| -> Value {
            let mut p = Map::new();
            let s = |keys: &[&str]| {
                chatmsg::first(r, keys)
                    .map(chatmsg::scalar_string)
                    .unwrap_or_default()
            };
            p.insert(
                "conversationId".into(),
                json!(s(&[
                    "openConversationId",
                    "openConversationID",
                    "conversationId",
                    "openCid",
                    "cid",
                    "id"
                ])),
            );
            p.insert(
                "name".into(),
                json!(s(&[
                    "name",
                    "groupName",
                    "title",
                    "conversationName",
                    "chatName"
                ])),
            );
            p.insert(
                "owner".into(),
                json!(s(&[
                    "ownerUserId",
                    "owner",
                    "ownerId",
                    "ownerOpenDingTalkId",
                    "ownerOpenId",
                    "groupOwnerId"
                ])),
            );
            let mc = chatmsg::first(
                r,
                &[
                    "memberCount",
                    "memberNum",
                    "memberSize",
                    "userCount",
                    "totalMember",
                    "count",
                ],
            )
            .and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            })
            .map(|f| f as i64);
            p.insert("memberCount".into(), json!(mc));
            p.insert(
                "type".into(),
                json!(s(&["groupType", "conversationType", "type", "chatType"])),
            );
            Value::Object(p)
        };
        let matches = |p: &Value| {
            filter
                .as_ref()
                .is_none_or(|f| p["type"].as_str().unwrap_or_default().trim().to_lowercase() == *f)
        };
        let max = o.max_items.map(u64::from).unwrap_or(0);
        let pages = if o.page_all { page_limit } else { 1 };
        let mut cursor = o.cursor.clone().filter(|c| !c.is_empty() && c != "0");
        let mut seen_c: HashSet<String> = cursor.iter().cloned().collect();
        let mut seen = HashSet::new();
        let mut groups: Vec<Value> = Vec::new();
        let mut l = PageLedger::default();
        let mut next: Option<String> = None;
        while l.pages < pages {
            page_delay(o.page_delay_ms.unwrap_or(0), l.pages).await;
            let eligible = groups.iter().filter(|g| matches(g)).count() as u64;
            let mut a = Map::new();
            a.insert("limit".into(), json!(request_size(limit, max, eligible)));
            if let Some(c) = &cursor {
                a.insert("cursor".into(), json!(c));
            }
            let data = match self
                .caller()
                .call("im", "list_my_groups_pagination", Value::Object(a))
                .await
            {
                Ok(d) => d,
                Err(e) if l.pages == 0 => return Err(e),
                Err(e) => {
                    l.stop(
                        "read_failure",
                        Some(
                            json!({ "page": l.pages + 1, "stage": "read", "error": e.to_string() }),
                        ),
                    );
                    break;
                }
            };
            l.pages += 1;
            let mut overflow = false;
            for r in chatmsg::items_by_keys(
                &data,
                &[
                    "result",
                    "list",
                    "groups",
                    "groupList",
                    "items",
                    "data",
                    "records",
                    "conversations",
                ],
            ) {
                let p = project(&r);
                let id = p["conversationId"].as_str().unwrap_or_default().to_string();
                if !id.is_empty() && !seen.insert(id) {
                    continue;
                }
                if max > 0
                    && matches(&p)
                    && groups.iter().filter(|g| matches(g)).count() as u64 >= max
                {
                    overflow = true;
                    l.truncated_result = true;
                    continue;
                }
                groups.push(p);
            }
            let pg = chatmsg::pagination(&data);
            if !o.page_all {
                l.has_more = pg.has_more.unwrap_or(false);
                let single_complete = pg.has_more == Some(false);
                next = chatmsg::cursor_string(&pg.next_cursor);
                l.complete = single_complete;
                l.pagination_known = pg.has_more.is_some();
                l.stop(
                    if single_complete {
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
                l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "下层未返回可靠的 hasMore" })));
                break;
            };
            l.has_more = has_more;
            if overflow {
                l.has_more = true;
                next = None;
                l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "匹配条数超过请求的剩余额度，无法生成不跳项的安全续页游标" })));
                break;
            }
            if !has_more {
                l.complete = true;
                l.stop("source_complete", None);
                break;
            }
            let Some(c) = chatmsg::cursor_string(&pg.next_cursor).filter(|c| !seen_c.contains(c))
            else {
                l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "nextCursor 缺失或停滞" })));
                break;
            };
            seen_c.insert(c.clone());
            next = Some(c.clone());
            cursor = Some(c);
            if max > 0 && groups.iter().filter(|g| matches(g)).count() as u64 >= max {
                l.truncated_result = true;
                l.stop("result_limit", None);
                break;
            }
        }
        if o.page_all {
            l.after_loop(pages);
        }
        groups.retain(|g| matches(g));
        let mut p = Map::new();
        p.insert("count".into(), json!(groups.len()));
        p.insert("groups".into(), Value::Array(groups));
        ledger(&mut p, &l);
        if l.has_more {
            if let Some(n) = next {
                p.insert("nextCursor".into(), json!(n));
            }
        }
        Ok(finish(p, "im/list_my_groups_pagination"))
    }

    /// 会话基础信息（`chat/get_conversation_info`）。只支持 Group / OpenDingTalkId。
    pub async fn conversation_info(&self, to: &Target) -> ApiResult {
        let args = match to {
            Target::Group(c) => json!({ "openConversationId": c }),
            Target::OpenDingTalkId(id) => json!({ "openDingTalkId": id }),
            _ => {
                return ApiResult::invalid(
                    "conversation_info 只支持 Target::Group 或 Target::OpenDingTalkId",
                )
            }
        };
        self.read("chat", "get_conversation_info", args).await
    }

    /// 群成员（`chat/get_group_members` + `bot/list_group_bots`），`group` 可传群名或 cid。
    pub async fn chat_members(&self, group: &str, o: ChatMembersOptions) -> ApiResult {
        let cid = match resolver::resolve_chat(self.caller(), group).await {
            Ok(c) => c.open_conversation_id,
            Err(e) => return Self::fail(e),
        };
        let want = |t: &str| o.member_types.is_empty() || o.member_types.iter().any(|x| x == t);
        let mut out = Map::new();
        let mut failures = Vec::new();
        if want("user") {
            let mut users = Vec::new();
            let mut cursor = o
                .cursor
                .clone()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "0".into());
            let mut seen = HashSet::from([cursor.clone()]);
            let pages = if o.single_page {
                1
            } else {
                o.page_limit.unwrap_or(50).max(1)
            };
            let mut complete = false;
            let mut next = None;
            for _ in 0..pages {
                let r = self
                    .read(
                        "chat",
                        "get_group_members",
                        json!({ "openconversation_id": cid, "cursor": cursor }),
                    )
                    .await;
                let Some(d) = r.data.clone().filter(|_| r.ok) else {
                    if users.is_empty() {
                        return r;
                    }
                    failures.push(
                        json!({ "stage": "user-members", "cursor": cursor, "error": r.error }),
                    );
                    break;
                };
                for m in chatmsg::items_by_keys(
                    &d,
                    &["result", "members", "memberList", "items", "list", "users"],
                ) {
                    let mut p = m.as_object().cloned().unwrap_or_default();
                    if let Some(n) =
                        chatmsg::first(&m, &["memberEmpName", "name", "nick", "userName"])
                    {
                        p.insert("name".into(), n.clone());
                    }
                    if let Some(i) = chatmsg::first(&m, &["openDingtalkId", "openDingTalkId"]) {
                        p.insert("openDingtalkId".into(), i.clone());
                    }
                    users.push(Value::Object(p));
                }
                let pg = chatmsg::pagination(&d);
                match (pg.has_more, chatmsg::cursor_string(&pg.next_cursor)) {
                    (Some(false), _) | (None, None) => {
                        complete = true;
                        break;
                    }
                    (_, Some(c)) if !seen.contains(&c) => {
                        seen.insert(c.clone());
                        next = Some(c.clone());
                        cursor = c;
                    }
                    _ => {
                        failures.push(json!({ "stage": "user-members", "error": "hasMore=true 但 nextCursor 缺失或停滞" }));
                        break;
                    }
                }
            }
            out.insert("users".into(), Value::Array(users));
            out.insert("usersComplete".into(), json!(complete));
            if !complete {
                out.insert("nextCursor".into(), json!(next));
            }
        }
        if want("bot") {
            let r = self
                .read(
                    "bot",
                    "list_group_bots",
                    json!({ "openConversationId": cid }),
                )
                .await;
            match r.data.clone().filter(|_| r.ok) {
                Some(d) => {
                    out.insert(
                        "bots".into(),
                        Value::Array(chatmsg::items_by_keys(
                            &d,
                            &["result", "bots", "robots", "items", "list"],
                        )),
                    );
                }
                None => failures.push(json!({ "stage": "bot-members", "error": r.error })),
            }
        }
        out.insert("openConversationId".into(), json!(cid));
        out.insert("failedCount".into(), json!(failures.len()));
        out.insert("failures".into(), Value::Array(failures));
        finish(out, "chat/get_group_members")
    }

    /// 置顶会话列表（`chat/list_top_conversations`），按类型本地过滤，默认逐个补查会话详情。
    pub async fn top_conversations(&self, o: TopConversationsOptions) -> ApiResult {
        let ty = o.conversation_type.clone().unwrap_or_else(|| "all".into());
        if !["all", "group", "direct", ""].contains(&ty.as_str()) {
            return ApiResult::invalid("conversation_type 只能是 all / group / direct");
        }
        let mut a = Map::new();
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            a.insert("limit".into(), json!(l));
        }
        if let Some(c) = o.cursor.filter(|c| *c > 0) {
            a.insert("cursor".into(), json!(c));
        }
        if o.exclude_muted {
            a.insert("excludeMuted".into(), json!(true));
        }
        let r = self
            .read("chat", "list_top_conversations", Value::Object(a))
            .await;
        let Some(data) = r.data.clone().filter(|_| r.ok) else {
            return r;
        };
        if let Err(e) = chatmsg::strict_collection(&data, &["conversations", "items", "list"])
            .or_else(|_| {
                let l = conv_list(
                    &data,
                    &[
                        "conversationList",
                        "conversations",
                        "topConversations",
                        "result",
                        "data",
                        "list",
                        "items",
                    ],
                );
                if l.is_empty() && !data.to_string().contains('[') {
                    Err(DtError::api("下游缺少明确的集合字段，无法判定结果为空"))
                } else {
                    Ok(l)
                }
            })
        {
            return Self::fail(e);
        }
        let mut rows: Vec<Value> = conv_list(
            &data,
            &[
                "conversationList",
                "conversations",
                "topConversations",
                "result",
                "data",
                "list",
                "items",
            ],
        )
        .iter()
        .map(|r| {
            let mut p = Map::new();
            for k in [
                "notificationOff",
                "unreadPoint",
                "lastMsgCreateAt",
                "singleChat",
            ] {
                if let Some(v) = r.get(k) {
                    p.insert(k.into(), v.clone());
                }
            }
            if let Some(v) = ["openConversationId", "conversationId", "id"]
                .iter()
                .find_map(|k| r.get(*k))
            {
                p.insert("openConversationId".into(), v.clone());
            }
            if let Some(v) = chatmsg::first(r, &["conversationName", "name", "title"]) {
                p.insert("conversationName".into(), v.clone());
            }
            if let Some(t) = conv_type(r) {
                p.insert("conversationType".into(), json!(t));
            }
            Value::Object(p)
        })
        .collect();
        if ty != "all" && !ty.is_empty() {
            rows.retain(|r| r.get("conversationType").and_then(Value::as_str) == Some(ty.as_str()));
        }
        let mut p = Map::new();
        let mut failures = Vec::new();
        if !o.no_detail {
            let ids: Vec<String> = rows
                .iter()
                .map(|r| chatmsg::first_string(r, &["openConversationId", "conversationId"]))
                .collect();
            if ids.iter().any(String::is_empty) {
                return ApiResult::invalid("会话条目缺少稳定 ID");
            }
            // 各会话详情互不依赖：有界并发，按原顺序回填
            let details: Vec<DtResult<Value>> = {
                use futures_util::StreamExt;
                futures_util::stream::iter(ids.iter().map(|id| {
                    self.caller().call(
                        "chat",
                        "get_conversation_info",
                        json!({ "openConversationId": id }),
                    )
                }))
                .buffered(4)
                .collect()
                .await
            };
            for ((r, id), d) in rows.iter_mut().zip(ids).zip(details) {
                let mut detail = None;
                if let Ok(d) = d {
                    let mut lvl = &d;
                    for _ in 0..8 {
                        if chatmsg::first_string(
                            lvl,
                            &["openConversationId", "conversationId", "openCid"],
                        ) == id
                        {
                            detail = Some(lvl.clone());
                            break;
                        }
                        match lvl
                            .get("result")
                            .filter(|v| v.is_object())
                            .or_else(|| lvl.get("conversationInfo").filter(|v| v.is_object()))
                        {
                            Some(n) => lvl = n,
                            None => break,
                        }
                    }
                }
                match detail {
                    Some(d) => r["detail"] = d,
                    None => failures.push(json!({ "stage": "conversation-detail", "id": id, "reason": "read_failed_or_identity_mismatch" })),
                }
            }
            p.insert("enrichmentComplete".into(), json!(failures.is_empty()));
        }
        p.insert("count".into(), json!(rows.len()));
        p.insert("requestedType".into(), json!(ty));
        p.insert("conversations".into(), Value::Array(rows));
        let pg = chatmsg::pagination(&data);
        if let Some(h) = pg.has_more {
            p.insert("hasMore".into(), json!(h));
            p.insert("complete".into(), json!(!h && failures.is_empty()));
        }
        if let Some(c) = pg.next_cursor {
            p.insert("nextCursor".into(), c);
        }
        if !failures.is_empty() {
            p.insert("complete".into(), json!(false));
        }
        p.insert("failedCount".into(), json!(failures.len()));
        p.insert("failures".into(), Value::Array(failures));
        finish(p, "chat/list_top_conversations")
    }

    /// 置顶 / 取消置顶会话（`im/set_top_conversation`，逐个调用），1-10 个。写操作。
    pub async fn set_top(&self, conversation_ids: impl StrList, top: bool) -> ApiResult {
        let ids = unique(conversation_ids.into_vec());
        if ids.is_empty() || ids.len() > 10 {
            return ApiResult::invalid("会话 ID 去重后必须为 1-10 个");
        }
        let label = if top { "setTop" } else { "unsetTop" };
        self.batch_write(
            label,
            "im",
            "set_top_conversation",
            ids.iter()
                .map(|id| {
                    (
                        id.clone(),
                        Ok(json!({ "openConversationId": id, "cid": id, "top": top })),
                    )
                })
                .collect(),
        )
        .await
    }

    pub(crate) async fn batch_write(
        &self,
        label: &str,
        product: &str,
        tool: &str,
        items: Vec<(String, DtResult<Value>)>,
    ) -> ApiResult {
        let mut results = Vec::new();
        let mut failed = 0;
        for (target, args) in items {
            let r = self
                .write(
                    WriteMeta::new(label).to(json!({ "target": target })),
                    product,
                    tool,
                    args,
                )
                .await;
            if !r.ok {
                failed += 1;
            }
            results.push(json!({ "target": target, "ok": r.ok, "error": r.error, "data": r.data }));
        }
        ApiResult {
            ok: failed == 0,
            error: (failed > 0).then(|| format!("{failed} 项失败")),
            data: Some(
                json!({ "contractVersion": "im.batch-write.v1", "requestedCount": results.len(), "succeededCount": results.len() - failed,
                "failedCount": failed, "partial": failed > 0 && failed < results.len(), "results": results }),
            ),
            dry_run: self.options().dry_run,
            tool: Some(format!("{product}/{tool}")),
            ..Default::default()
        }
    }

    /* ---------------- 群管理 ---------------- */

    /// 建群（`im/create_group_conversation`），自动把自己加为成员；可选建群后添加机器人。写操作。
    pub async fn chat_create(&self, o: ChatCreateOptions) -> ApiResult {
        let bots = unique(o.bots.clone());
        if bots.len() > 10 {
            return ApiResult::invalid("最多添加 10 个机器人");
        }
        let gtype = o.group_type.clone().unwrap_or_else(|| "INTERNAL".into());
        if !["INTERNAL", "EXTERNAL", "NORMAL"].contains(&gtype.as_str()) {
            return ApiResult::invalid("group_type 只能是 INTERNAL / EXTERNAL / NORMAL");
        }
        let args = async {
            let mut members = Vec::new();
            let owner = match (&o.owner_open_dingtalk_id, &o.owner_query) {
                (Some(id), Some(_)) if !id.is_empty() => {
                    return Err(DtError::validation(
                        "owner_open_dingtalk_id 与 owner_query 互斥",
                    ))
                }
                (Some(id), _) if !id.is_empty() => Some(id.clone()),
                (_, Some(q)) if !q.is_empty() => Some(
                    resolver::resolve_user(self.caller(), q, Need::OpenDingTalkId)
                        .await?
                        .open_dingtalk_id,
                ),
                _ => None,
            };
            match &owner {
                Some(ow) => members.push(ow.clone()),
                None => {
                    let me = match self.user().and_then(|u| u.user_id) {
                        Some(u) => u,
                        None => {
                            let v = self
                                .caller()
                                .call("contact", "get_current_user_profile", Value::Null)
                                .await?;
                            crate::dingtalk::profile_from_response(&v, "").0
                        }
                    };
                    if me.is_empty() {
                        return Err(DtError::validation("无法确定本人 userId"));
                    }
                    members.push(me);
                }
            }
            for u in &o.users {
                let u = u.trim().to_string();
                if !u.is_empty() && !members.contains(&u) {
                    members.push(u);
                }
            }
            let mut fails = Vec::new();
            for q in unique(o.member_query.clone()) {
                match resolver::resolve_user(self.caller(), &q, Need::Any).await {
                    Ok(u) => {
                        let id = if u.user_id.is_empty() {
                            u.open_dingtalk_id
                        } else {
                            u.user_id
                        };
                        if !members.contains(&id) {
                            members.push(id);
                        }
                    }
                    Err(e) => fails.push(format!("{q}：{e}")),
                }
            }
            if !fails.is_empty() {
                return Err(DtError::resolution(format!(
                    "{} 个成员未能唯一解析：{}",
                    fails.len(),
                    fails.join("；")
                )));
            }
            let mut a = Map::new();
            a.insert("groupMembers".into(), json!(members));
            a.insert("groupType".into(), json!(gtype));
            if let Some(n) = o.name.as_deref().filter(|n| !n.trim().is_empty()) {
                a.insert("groupName".into(), json!(n));
            }
            if o.thread {
                a.insert("convThreadEnabled".into(), json!(true));
            }
            if let Some(ow) = owner {
                a.insert("ownerOpenDingTalkId".into(), json!(ow));
            }
            Ok(Value::Object(a))
        }
        .await;
        let mut r = self
            .write(
                WriteMeta::new("chatCreate").to(json!({ "name": o.name })),
                "im",
                "create_group_conversation",
                args,
            )
            .await;
        if !r.ok {
            return r;
        }
        if let Some(Value::Object(d)) = r.data.as_mut() {
            if let Some(Value::Object(res)) = d.get_mut("result") {
                if let Some(c) = res.remove("openCid") {
                    res.insert("openConversationId".into(), c);
                }
                res.remove("cid");
            }
        }
        if bots.is_empty() {
            return r;
        }
        if r.dry_run {
            r.data = Some(
                json!({ "createArguments": r.arguments, "bots": bots, "addBotTarget": "created openConversationId", "atomic": false }),
            );
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        let cid = ["openConversationId", "openCid"]
            .iter()
            .find_map(|k| {
                data.get(*k)
                    .or_else(|| data.get("result").and_then(|x| x.get(*k)))
                    .or_else(|| data.get("data").and_then(|x| x.get(*k)))
            })
            .map(chatmsg::scalar_string)
            .unwrap_or_default();
        if cid.is_empty() {
            return ApiResult {
                ok: false,
                error: Some(
                    "群已创建但没有返回 openConversationId，机器人未添加；不要重新建群".into(),
                ),
                data: Some(
                    json!({ "createdGroup": data, "botsAdded": false, "reason": "created_conversation_id_missing" }),
                ),
                ..r
            };
        }
        let mut results = Vec::new();
        let mut failed = Vec::new();
        for b in &bots {
            let br = self
                .write(
                    WriteMeta::new("addBotToGroup").to(json!({ "group": cid, "robotCode": b })),
                    "bot",
                    "add_robot_to_group",
                    Ok(json!({ "openConversationId": cid, "robotCode": b })),
                )
                .await;
            if !br.ok {
                failed.push(b.clone());
            }
            results.push(
                json!({ "robotCode": b, "success": br.ok, "result": br.data, "error": br.error }),
            );
        }
        let mut d = data.as_object().cloned().unwrap_or_default();
        d.insert("openConversationId".into(), json!(cid));
        d.insert("botResults".into(), Value::Array(results));
        d.insert("failedBotCount".into(), json!(failed.len()));
        d.insert("atomic".into(), json!(false));
        if !failed.is_empty() {
            d.insert(
                "recovery".into(),
                json!(format!(
                    "只对失败的机器人重试 add_bot_to_group({cid}, ..)；不要重新建群"
                )),
            );
        }
        ApiResult {
            ok: failed.is_empty(),
            error: (!failed.is_empty()).then(|| {
                format!(
                    "群已创建，但 {} 个机器人添加失败：{}",
                    failed.len(),
                    failed.join(",")
                )
            }),
            data: Some(Value::Object(d)),
            ..r
        }
    }

    /// 往群里加机器人（`bot/add_robot_to_group`）。写操作。
    pub async fn add_bot_to_group(&self, conversation_id: &str, robot_code: &str) -> ApiResult {
        self.write(
            WriteMeta::new("addBotToGroup")
                .to(json!({ "group": conversation_id, "robotCode": robot_code })),
            "bot",
            "add_robot_to_group",
            Ok(json!({ "openConversationId": conversation_id, "robotCode": robot_code })),
        )
        .await
    }

    /// 改群名（`chat/update_group_name`），`group` 可传群名或 cid。写操作。
    pub async fn chat_rename(&self, group: &str, name: &str) -> ApiResult {
        let args = resolver::resolve_chat(self.caller(), group)
            .await
            .map(|c| json!({ "openconversation_id": c.open_conversation_id, "group_name": name }));
        self.write(
            WriteMeta::new("chatRename").to(json!({ "group": group, "name": name })),
            "chat",
            "update_group_name",
            args,
        )
        .await
    }

    /* ---------------- 收藏 ---------------- */

    /// 收藏消息（`im/add_message_favorite`，逐条），1-10 条。写操作。
    pub async fn flag_messages(
        &self,
        message_ids: impl StrList,
        conversation_id: Option<&str>,
    ) -> ApiResult {
        self.flag_op(
            "flagCreate",
            "add_message_favorite",
            message_ids.into_vec(),
            conversation_id,
        )
        .await
    }

    /// 取消收藏（`im/remove_message_favorite`，逐条），1-10 条。写操作。
    pub async fn unflag_messages(
        &self,
        message_ids: impl StrList,
        conversation_id: Option<&str>,
    ) -> ApiResult {
        self.flag_op(
            "flagCancel",
            "remove_message_favorite",
            message_ids.into_vec(),
            conversation_id,
        )
        .await
    }

    async fn flag_op(
        &self,
        label: &str,
        tool: &str,
        ids: Vec<String>,
        cid: Option<&str>,
    ) -> ApiResult {
        let uniq = unique(ids);
        if uniq.is_empty() || uniq.len() > 10 {
            return ApiResult::invalid("消息 ID 去重后必须为 1-10 条");
        }
        // 1-10 条，一次批量查询即可
        let found = chat::exact_messages(self.caller(), cid, &uniq).await;
        let items = uniq
            .into_iter()
            .zip(found)
            .map(|(id, m)| {
                let args = m.map(|m| json!({ "openMessageId": id, "openConversationId": chat::conversation_id_of(&m) }));
                (id, args)
            })
            .collect();
        self.batch_write(label, "im", tool, items).await
    }

    /// 按姓名逐一给多人发同一条单聊（dws `+broadcast`，企业人员搜索解析姓名）。写操作。
    pub async fn broadcast(&self, names: impl StrList, content: &str) -> ApiResult {
        let o = chat::MsgOpts {
            ai_tag: self.options().ai_tag,
            ..Default::default()
        };
        let mut sent = Vec::new();
        let mut failed = Vec::new();
        for name in unique(names.into_vec()) {
            let u = match resolver::resolve_enterprise_user(self.caller(), &name, Need::Any).await {
                Ok(u) => u,
                Err(e) => {
                    failed.push(format!("{name}（{e}）"));
                    continue;
                }
            };
            let to = if u.open_dingtalk_id.is_empty() {
                ResolvedTarget::UserId(u.user_id.clone())
            } else {
                ResolvedTarget::OpenDingTalkId(u.open_dingtalk_id.clone())
            };
            let r = self
                .write(
                    WriteMeta::new("broadcast")
                        .input(content)
                        .to(json!({ "name": name })),
                    "chat",
                    "send_personal_message",
                    Ok(chat::broadcast_args(&to, content, &o)),
                )
                .await;
            let who = if u.name.is_empty() {
                name.clone()
            } else {
                u.name.clone()
            };
            if r.ok {
                sent.push(who);
            } else {
                failed.push(format!(
                    "{name}（发送失败：{}）",
                    r.error.unwrap_or_default()
                ));
            }
        }
        // 保持原语义：至少一人收到即 ok=true。部分失败时写 error 并标 partial，调用方不会误以为全部送达
        let partial = !sent.is_empty() && !failed.is_empty();
        let error = if sent.is_empty() {
            Some("没有任何人收到消息，请检查姓名是否正确".to_string())
        } else if partial {
            Some(format!("{} 人未收到：{}", failed.len(), failed.join("；")))
        } else {
            None
        };
        ApiResult {
            ok: !sent.is_empty(),
            error,
            data: Some(
                json!({ "sentCount": sent.len(), "failedCount": failed.len(), "partial": partial, "sent": sent, "failed": failed }),
            ),
            dry_run: self.options().dry_run,
            ..Default::default()
        }
    }

    /* ---------------- 事件订阅 ---------------- */

    async fn event_client(&self) -> DtResult<EventClient> {
        let dt = self
            .dingtalk()
            .ok_or_else(|| DtError::validation("with_caller 构造的 bot 没有登录态"))?;
        EventClient::new(dt.session().clone()).await
    }

    /// 个人事件目录（dws `event list`）：内置官方事件 + 远端自建应用事件（`GET /dws/event/catalog`）。
    pub async fn event_list(&self, o: EventListOptions) -> ApiResult {
        let category = o
            .category
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let keyword = o
            .keyword
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let producer = o
            .producer_app_id
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let app_event = category == "appEvent";
        let remote_category = if app_event {
            String::new()
        } else {
            category.clone()
        };
        let mut official: Vec<Value> = if !producer.is_empty() || app_event {
            vec![]
        } else {
            DEFINITIONS
                .iter()
                .filter(|d| d.public)
                .filter(|d| category.is_empty() || d.category == category)
                .filter(|d| !o.enabled_only || d.status == "enabled")
                .filter(|d| o.include_pending || d.status != "pending")
                .filter(|d| keyword.is_empty() || d.key.eq_ignore_ascii_case(&keyword))
                .map(def_json)
                .collect()
        };
        let official_category = DEFINITIONS
            .iter()
            .any(|d| d.public && d.category == category);
        if !category.is_empty() && !app_event && producer.is_empty() && official_category {
            return ApiResult {
                ok: true,
                data: Some(json!({ "events": official })),
                ..Default::default()
            };
        }
        let client = match self.event_client().await {
            Ok(c) => c,
            Err(e) => {
                return ApiResult {
                    ok: true,
                    error: Some(format!(
                        "未登录或凭证缺失，自建应用事件目录不可用，仅展示内置官方事件（{e}）"
                    )),
                    data: Some(json!({ "events": official })),
                    ..Default::default()
                }
            }
        };
        match client
            .list_catalog(&remote_category, &keyword, &producer)
            .await
        {
            Ok(remote) => {
                for ev in remote {
                    let key = ev["event_key"].as_str().unwrap_or_default();
                    if DEFINITIONS.iter().any(|d| d.key == key) {
                        continue;
                    }
                    if !remote_category.is_empty()
                        && ev["category"].as_str() != Some(remote_category.as_str())
                    {
                        continue;
                    }
                    official.push(ev);
                }
                ApiResult {
                    ok: true,
                    data: Some(json!({ "events": official })),
                    tool: Some("dws/event/catalog".into()),
                    ..Default::default()
                }
            }
            Err(e) if category.is_empty() && keyword.is_empty() && producer.is_empty() => {
                ApiResult {
                    ok: true,
                    error: Some(format!("应用事件目录获取失败（{e}），仅展示内置官方事件")),
                    data: Some(json!({ "events": official })),
                    ..Default::default()
                }
            }
            Err(e) => Self::fail(e),
        }
    }

    /// 当前身份的个人事件订阅（dws `event status`）。status 默认 `active`，`all` 不过滤。
    pub async fn event_status(&self, o: EventStatusOptions) -> ApiResult {
        if let Some(k) = o.event.as_deref() {
            if DEFINITIONS.iter().any(|d| d.key == k && !d.public) {
                return ApiResult::invalid(&format!("event {k} is not publicly available yet"));
            }
        }
        let status = o.status.clone().unwrap_or_else(|| "active".into());
        match self.event_client().await {
            Ok(c) => match c.list_subscriptions().await {
                Ok(list) => {
                    let subs: Vec<Value> = list
                        .into_iter()
                        .filter(|s| {
                            status.is_empty()
                                || status == "all"
                                || s["status"].as_str() == Some(status.as_str())
                        })
                        .filter(|s| {
                            o.event
                                .as_deref()
                                .is_none_or(|e| s["event_key"].as_str() == Some(e))
                        })
                        .filter(|s| {
                            o.subscribe_id
                                .as_deref()
                                .is_none_or(|id| s["subscribe_id"].as_str() == Some(id))
                        })
                        .collect();
                    let id = c.identity();
                    let nz = |s: &str| {
                        if s.is_empty() {
                            "unknown".to_string()
                        } else {
                            s.to_string()
                        }
                    };
                    ApiResult {
                        ok: true,
                        data: Some(
                            json!({ "identity": { "client_id": id.client_id, "corp_id": nz(&id.corp_id), "user_id": nz(&id.user_id), "source_id": id.source_id },
                            "subscriptions": subs }),
                        ),
                        ..Default::default()
                    }
                }
                Err(e) => Self::fail(e),
            },
            Err(e) => Self::fail(e),
        }
    }

    /// 取消个人事件订阅（dws `event stop`）。`None` = 取消当前身份的全部订阅（包括 dws 建的）。
    /// 高风险写操作，受 dry_run 控制。
    pub async fn event_stop(&self, subscribe_id: Option<&str>) -> ApiResult {
        let c = match self.event_client().await {
            Ok(c) => c,
            Err(e) => return Self::fail(e),
        };
        let ids: Vec<String> = match subscribe_id {
            Some(id) => vec![id.to_string()],
            None => match c.list_subscriptions().await {
                Ok(l) => l
                    .iter()
                    .filter_map(|s| {
                        s.get("subscribe_id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .collect(),
                Err(e) => return Self::fail(e),
            },
        };
        if self.options().dry_run {
            self.log(json!({ "dir": "out", "dryRun": true, "action": "eventStop", "to": { "subscribeIds": ids } }));
            return ApiResult {
                ok: true,
                dry_run: true,
                data: Some(json!({ "subscribeIds": ids })),
                ..Default::default()
            };
        }
        let mut stopped = Vec::new();
        let mut failed = Vec::new();
        for id in ids {
            match c.cancel_subscription(&id).await {
                Ok(()) => stopped.push(id),
                Err(e) => failed.push(json!({ "subscribeId": id, "error": e.to_string() })),
            }
        }
        self.log(json!({ "dir": if failed.is_empty() { "out" } else { "fail" }, "action": "eventStop", "to": { "stopped": stopped, "failed": failed } }));
        ApiResult {
            ok: failed.is_empty(),
            data: Some(json!({ "stopped": stopped, "failed": failed })),
            ..Default::default()
        }
    }
}
