//! IM 补全：dws `chat` 里前一版没有移植的命令（消息编辑 / 合并转发 / 已读状态 / Pin / 置顶消息 /
//! 文字表情 / 机器人撤回与群引用、会话免打扰 / 红点 / 隐藏 / 会话分组、群管理与群身份、机器人搜索）。
//!
//! 移植自 dws `internal/shortcut/chat/{chat_conversation,chat_group,chat_message,chat_bot,
//! messages_edit,messages_resource_folder,parity_optimization,reply_extensions}.go` 与
//! `internal/helpers/chat_batch_audit_join.go`。每个方法注释里标了对应的 dws 命令。
//!
//! 写操作走 [`Client::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。

use crate::types::GroupType;
use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, Client, ReplyOptions, SendParams, WriteMeta};
use crate::dingtalk::chat;
use crate::dingtalk::chatmsg;
use crate::dingtalk::resolver;
use crate::dingtalk::{DtError, DtResult};
use crate::guards::StrList;
use crate::history::{finish, page_delay, PageLedger};
use crate::util::hash_key;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `edit_message` 选项（`chat +messages-edit`）。
#[derive(Debug, Clone, Default)]
pub struct EditMessageOptions {
    /// Markdown 标题，省略取正文首行
    pub title: Option<String>,
    /// 源消息所在会话（校验用，可省略）
    pub conversation_id: Option<String>,
    pub at_open_dingtalk_ids: Vec<String>,
    pub at_all: bool,
}

/// 文字表情（`+messages-add-text-emotion` / `+messages-remove-text-emotion`）。
#[derive(Debug, Clone, Default)]
pub struct TextEmotion {
    /// `create_text_emotion` 返回的 emotionId
    pub emotion_id: String,
    pub emotion_name: String,
    pub text: String,
    /// 背景 ID，如 `im_bg_5`
    pub background_id: String,
}

/// `search_groups` 选项（`chat +chat-search`）。
#[derive(Debug, Clone, Default)]
pub struct ChatSearchOptions {
    pub query: String,
    /// 只返回这种群类型
    pub group_type: Option<GroupType>,
    /// 每页 1-100（默认 20）
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub page_all: bool,
    /// 1-500（默认 50，仅 page_all）
    pub page_limit: Option<u32>,
    pub page_delay_ms: Option<u64>,
    pub exclude_muted: bool,
}

/// 入群申请审批（`chat +chat-audit-join` / `+chat-batch-audit-join`）。
#[derive(Debug, Clone, Default)]
pub struct JoinAudit {
    /// 申请记录 ID（`list_join_requests` 返回）
    pub apply_record_id: i64,
    /// 单条审批的状态原样透传；批量只允许 `AuditApprove` / `AuditRefuse`
    pub status: String,
    /// 申请人 userId；批量时也可以是 openDingTalkId（同批必须统一）
    pub applicant: String,
    /// 邀请人 userId；批量时也可以是 openDingTalkId
    pub inviter: String,
    pub description: Option<String>,
}

/// `list_my_chats` 选项（`chat +chat-list-mine`）。
#[derive(Debug, Clone, Default)]
pub struct ChatListMineOptions {
    /// 按角色过滤（服务端 roleFilter，如 owner / admin）
    pub role: Option<String>,
    pub limit: Option<u32>,
    pub exclude_muted: bool,
}

/* ------------------------------------------------------------------ */
/* 工具函数                                                            */
/* ------------------------------------------------------------------ */

fn uniq(v: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in v {
        let s = s.trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn required(v: &str, name: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(DtError::validation(format!("{name} 不能为空")))
    } else {
        Ok(t.to_string())
    }
}

fn is_open_id(v: &str) -> bool {
    resolver::looks_like_open_dingtalk_id(v)
}

/// dws `splitIDs`：按 openDingTalkId 格式把列表拆成 (userIds, openDingTalkIds)。
fn split_ids(v: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut u, mut o) = (Vec::new(), Vec::new());
    for s in uniq(v.to_vec()) {
        if is_open_id(&s) {
            o.push(s);
        } else {
            u.push(s);
        }
    }
    (u, o)
}

/// `user` 字段：openDingTalkId 用 `openDingTalkId`，否则 `userId`（dws `chatRoleUserParams`）。
fn user_param(m: &mut Map<String, Value>, user: &str) {
    if is_open_id(user) {
        m.insert("openDingTalkId".into(), json!(user));
    } else {
        m.insert("userId".into(), json!(user));
    }
}

/// 在 data / result / data 里按候选键取列表，再把每项按 `fields` 投影（取第一个存在的键）。
fn project_rows(data: &Value, list_keys: &[&str], fields: &[(&str, &[&str])]) -> Vec<Value> {
    chatmsg::items_by_keys(data, list_keys)
        .iter()
        .map(|r| {
            let mut p = Map::new();
            for (name, keys) in fields {
                if let Some(v) = chatmsg::first(r, keys) {
                    p.insert((*name).into(), v.clone());
                }
            }
            if p.is_empty() {
                r.clone()
            } else {
                Value::Object(p)
            }
        })
        .collect()
}

fn read_fail(tool: &str, e: DtError) -> ApiResult {
    ApiResult {
        tool: Some(tool.into()),
        ..ApiResult::err(&e)
    }
}

/// 结果里是否有明确的 `success: true`（顶层或 result 里）。
fn has_success(v: &Value) -> bool {
    v.get("success") == Some(&Value::Bool(true))
        || v.get("result").and_then(|r| r.get("success")) == Some(&Value::Bool(true))
        || v.get("result") == Some(&Value::Bool(true))
}

/// dws `chatRoleIDsFromUserQuery`：(roleIds, 是否能识别)。
fn role_ids_of(data: &Value) -> (Vec<String>, bool) {
    let mut raw = data.get("result").unwrap_or(data);
    if let Some(o) = raw.as_object() {
        match ["roles", "list", "items", "openRoleIds", "roleIds"]
            .iter()
            .find_map(|k| o.get(*k))
        {
            Some(v) => raw = v,
            None => {
                let id = o.get("openRoleId").map(chatmsg::scalar_string).unwrap_or_default();
                return if id.is_empty() {
                    (vec![], false)
                } else {
                    (vec![id], true)
                };
            }
        }
    }
    let Some(items) = raw.as_array() else {
        return (vec![], false);
    };
    let ids = items
        .iter()
        .filter_map(|it| match it {
            Value::String(s) => Some(s.trim().to_string()),
            Value::Object(_) => chatmsg::first(it, &["openRoleId", "roleId", "id"]).map(chatmsg::scalar_string),
            _ => None,
        })
        .filter(|s| !s.is_empty())
        .collect();
    (uniq(ids), true)
}

impl Client {
    /// 群名或 openConversationId → openConversationId（群名必须唯一命中）。
    async fn cid_of(&self, group: &str) -> DtResult<String> {
        let g = required(group, "group")?;
        Ok(resolver::resolve_chat(self.caller(), &g).await?.open_conversation_id)
    }

    /// 一次写调用；`args` 准备失败时也记一条 fail 日志。
    async fn w(&self, label: &str, product: &str, tool: &str, args: DtResult<Value>) -> ApiResult {
        let to = args
            .as_ref()
            .ok()
            .and_then(|a| chatmsg::first(a, &["openConversationId", "openMessageId", "srcOpenCid"]).cloned())
            .unwrap_or(Value::Null);
        self.write(WriteMeta::new(label).to(json!({ "target": to })), product, tool, args)
            .await
    }

    /* ================================================================ */
    /* 消息                                                             */
    /* ================================================================ */

    /// 编辑自己发过的 Markdown 消息（`chat +messages-edit` → `im/edit_message`）。
    /// 先按消息 ID 精确定位源消息；服务端没有返回明确的成功标志时 `ok=false`，需要读回消息核实。
    pub async fn edit_message(
        &self,
        message_id: &str,
        markdown: &str,
        o: EditMessageOptions,
    ) -> ApiResult {
        let args = async {
            let mid = required(message_id, "message_id")?;
            if markdown.trim().is_empty() {
                return Err(DtError::validation("编辑正文不能为空"));
            }
            let ids = uniq(o.at_open_dingtalk_ids.clone());
            if let Some(bad) = ids.iter().find(|i| !is_open_id(i)) {
                return Err(DtError::validation(format!("at_open_dingtalk_ids 里 {bad} 不是 openDingTalkId")));
            }
            let m = chat::exact_message(self.caller(), o.conversation_id.as_deref(), &mid).await?;
            let cid = chat::conversation_id_of(&m);
            let body = chat::normalize_mentions(markdown, &ids, o.at_all);
            let title = o
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| chat::default_title(markdown));
            let content = chatmsg::sorted(
                json!({ "text": body, "title": title }).as_object().cloned().unwrap(),
            )
            .to_string();
            let mut a = json!({ "openConversationId": cid, "openMessageId": mid, "content": content });
            if o.at_all {
                a["atAll"] = json!(true);
            }
            if !ids.is_empty() {
                a["atOpenDingTalkIds"] = json!(ids);
            }
            Ok(a)
        }
        .await;
        let mut r = self
            .write(
                WriteMeta::new("editMessage").input(markdown).to(json!({ "messageId": message_id })),
                "im",
                "edit_message",
                args,
            )
            .await;
        if r.ok && !r.dry_run && !r.data.as_ref().is_some_and(has_success) {
            r.ok = false;
            r.error = Some("编辑请求已返回，但缺少明确的成功标志；请读取目标消息核实，不要盲目重试".into());
        }
        r
    }

    /// 合并转发多条消息（`chat +messages-combine-forward` → `im/combine_forward_messages`）。
    pub async fn combine_forward(
        &self,
        src_conversation_id: &str,
        message_ids: impl StrList,
        dest_conversation_id: &str,
    ) -> ApiResult {
        let ids = uniq(message_ids.into_vec());
        let args = (|| {
            let src = required(src_conversation_id, "src_conversation_id")?;
            let dest = required(dest_conversation_id, "dest_conversation_id")?;
            if ids.is_empty() {
                return Err(DtError::validation("message_ids 不能为空"));
            }
            let uuid = hash_key("cfwd", &format!("{src}:{}>{dest}", ids.join(",")));
            Ok(json!({ "srcOpenCid": src, "srcOpenMessageIds": ids, "destOpenCid": dest, "uuid": uuid }))
        })();
        self.w("combineForward", "im", "combine_forward_messages", args).await
    }

    /// 转发话题（`chat +messages-forward-topic` → `im/forward_topic`）。
    pub async fn forward_topic(
        &self,
        src_message_id: &str,
        src_conversation_id: &str,
        src_thread_id: &str,
        dest_conversation_id: &str,
    ) -> ApiResult {
        let args = (|| {
            Ok(json!({
                "srcOpenMessageId": required(src_message_id, "src_message_id")?,
                "srcOpenConversationId": required(src_conversation_id, "src_conversation_id")?,
                "srcOpenConvThreadId": required(src_thread_id, "src_thread_id")?,
                "destOpenConversationId": required(dest_conversation_id, "dest_conversation_id")?,
            }))
        })();
        self.w("forwardTopic", "im", "forward_topic", args).await
    }

    /// 批量撤回自己发的消息（`chat +messages-recall --message-ids`），逐条调用 `im/recall_message`。
    pub async fn recall_many(&self, message_ids: impl StrList, conversation_id: Option<&str>) -> ApiResult {
        let ids = uniq(message_ids.into_vec());
        if ids.is_empty() {
            return ApiResult::invalid("message_ids 不能为空");
        }
        // 没给会话 ID 时一次批量查出所有消息的会话，不再逐条查询
        let cids: Vec<DtResult<String>> = match conversation_id.filter(|c| !c.trim().is_empty()) {
            Some(c) => ids.iter().map(|_| Ok(c.trim().to_string())).collect(),
            None => chat::exact_messages(self.caller(), None, &ids)
                .await
                .into_iter()
                .map(|r| r.map(|m| chat::conversation_id_of(&m)))
                .collect(),
        };
        let items = ids
            .iter()
            .zip(cids)
            .map(|(id, cid)| {
                let args = cid.map(|cid| json!({ "openConversationId": cid, "openMessageId": id }));
                (id.clone(), args)
            })
            .collect();
        self.batch_write("recall", "im", "recall_message", items).await
    }

    /// 消息已读 / 未读状态（`chat +messages-read-status` → `im/query_msg_read_status`）。只读。
    /// `users` 可选：只查这些人（userId 或 openDingTalkId；userId 会先换成 openDingTalkId）。
    pub async fn get_read_status(
        &self,
        message_id: &str,
        conversation_id: Option<&str>,
        users: impl StrList,
    ) -> ApiResult {
        const TOOL: &str = "im/query_msg_read_status";
        let users = users.into_vec();
        let r = async {
            let mid = required(message_id, "message_id")?;
            let m = chat::exact_message(self.caller(), conversation_id, &mid).await?;
            let mut a = json!({ "openMessageId": mid, "openConversationId": chat::conversation_id_of(&m) });
            let (uids, mut oids) = split_ids(&users);
            for u in uids {
                oids.push(resolver::open_id_of_user_id(self.caller(), &u).await?);
            }
            let oids = uniq(oids);
            if !oids.is_empty() {
                a["targetOpenDingTalkIds"] = json!(oids);
            }
            let data = self.caller().call("im", "query_msg_read_status", a).await?;
            if !oids.is_empty() {
                // 返回里出现非请求目标就拒绝输出（dws 同样处理）
                fn check(v: &Value, allowed: &HashSet<&str>) -> bool {
                    match v {
                        Value::Array(a) => a.iter().all(|x| check(x, allowed)),
                        Value::Object(m) => {
                            for k in ["openDingTalkId", "openDingtalkId", "targetOpenDingTalkId"] {
                                if let Some(id) = m.get(k).and_then(Value::as_str) {
                                    if !id.trim().is_empty() && !allowed.contains(id) {
                                        return false;
                                    }
                                }
                            }
                            m.values().all(|x| check(x, allowed))
                        }
                        _ => true,
                    }
                }
                let allowed: HashSet<&str> = oids.iter().map(String::as_str).collect();
                if !check(&data, &allowed) {
                    return Err(DtError::api("已读查询返回了非请求目标，拒绝输出"));
                }
            }
            Ok(data)
        }
        .await;
        match r {
            Ok(d) => ApiResult { ok: true, data: Some(d), tool: Some(TOOL.into()), ..Default::default() },
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 钉住消息（`chat +messages-set-pin` → `im/set_pin_message`）。
    pub async fn pin_message(&self, conversation_id: &str, message_id: &str) -> ApiResult {
        self.pin_like("pinMessage", "set_pin_message", conversation_id, message_id, true).await
    }

    /// 取消钉住（`chat +messages-unset-pin` → `im/unset_pin_message`）。
    pub async fn unpin_message(&self, conversation_id: &str, message_id: &str) -> ApiResult {
        self.pin_like("unpinMessage", "unset_pin_message", conversation_id, message_id, true).await
    }

    /// 置顶消息（`chat +messages-set-top` → `im/set_top_message`）。
    pub async fn top_message(&self, conversation_id: &str, message_id: &str) -> ApiResult {
        self.pin_like("topMessage", "set_top_message", conversation_id, message_id, false).await
    }

    /// 取消置顶消息（`chat +messages-unset-top` → `im/unset_top_message`）。
    pub async fn untop_message(&self, conversation_id: &str, message_id: &str) -> ApiResult {
        self.pin_like("untopMessage", "unset_top_message", conversation_id, message_id, false).await
    }

    async fn pin_like(&self, label: &str, tool: &str, cid: &str, mid: &str, with_cid: bool) -> ApiResult {
        let args = (|| {
            let c = required(cid, "conversation_id")?;
            let mut a = json!({ "openConversationId": c, "openMessageId": required(mid, "message_id")? });
            if with_cid {
                a["cid"] = json!(c);
            }
            Ok(a)
        })();
        self.w(label, "im", tool, args).await
    }

    /// 会话里钉住的消息（`chat +messages-list-pin` → `im/list_pin_messages`）。只读。
    pub async fn list_pins(&self, conversation_id: &str, cursor: Option<&str>, size: Option<u32>) -> ApiResult {
        const TOOL: &str = "im/list_pin_messages";
        let cid = match required(conversation_id, "conversation_id") {
            Ok(c) => c,
            Err(e) => return read_fail(TOOL, e),
        };
        let mut a = json!({ "openConversationId": cid, "cid": cid });
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            a["cursor"] = json!(c);
        }
        if let Some(s) = size.filter(|s| *s > 0) {
            a["count"] = json!(s);
        }
        match self.caller().call("im", "list_pin_messages", a).await {
            Ok(d) => {
                let pins = project_rows(
                    &d,
                    &["pins", "pinMessages", "messages", "list", "items", "result"],
                    &[
                        ("messageId", &["openMessageId", "messageId", "msgId", "openMsgId"]),
                        ("senderId", &["senderOpenDingTalkId", "senderId", "openDingTalkId", "operatorOpenDingTalkId"]),
                        ("pinTime", &["pinTime", "createTime", "gmtCreate"]),
                        ("conversationId", &["openConversationId", "conversationId"]),
                    ],
                );
                let pg = chatmsg::pagination(&d);
                let mut p = Map::new();
                p.insert("count".into(), json!(pins.len()));
                p.insert("pins".into(), Value::Array(pins));
                if let Some(h) = pg.has_more {
                    p.insert("hasMore".into(), json!(h));
                }
                if let Some(c) = pg.next_cursor {
                    p.insert("nextCursor".into(), c);
                }
                p.insert("raw".into(), d);
                finish(p, TOOL)
            }
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 创建文字表情，拿到 emotionId（`chat +messages-create-text-emotion` → `im/create_text_emotion`）。
    pub async fn create_text_emotion(&self, emotion_name: &str, text: &str, background_id: Option<&str>) -> ApiResult {
        let args = (|| {
            let mut a = json!({ "emotionName": required(emotion_name, "emotion_name")?, "text": required(text, "text")? });
            if let Some(b) = background_id.filter(|b| !b.trim().is_empty()) {
                a["backgroundId"] = json!(b.trim());
            }
            Ok(a)
        })();
        self.w("createTextEmotion", "im", "create_text_emotion", args).await
    }

    /// 给消息加文字表情回应（`chat +messages-add-text-emotion` → `im/add_text_emotion`）。
    pub async fn add_text_emotion(&self, conversation_id: &str, message_id: &str, e: &TextEmotion) -> ApiResult {
        self.text_emotion("addTextEmotion", "add_text_emotion", conversation_id, message_id, e).await
    }

    /// 取消文字表情回应（`chat +messages-remove-text-emotion` → `im/remove_text_emotion`）。
    pub async fn remove_text_emotion(&self, conversation_id: &str, message_id: &str, e: &TextEmotion) -> ApiResult {
        self.text_emotion("removeTextEmotion", "remove_text_emotion", conversation_id, message_id, e).await
    }

    async fn text_emotion(&self, label: &str, tool: &str, cid: &str, mid: &str, e: &TextEmotion) -> ApiResult {
        let args = (|| {
            Ok(json!({
                "openConversationId": required(cid, "conversation_id")?,
                "openMsgId": required(mid, "message_id")?,
                "emotionId": required(&e.emotion_id, "emotion_id")?,
                "emotionName": required(&e.emotion_name, "emotion_name")?,
                "text": required(&e.text, "text")?,
                "backgroundId": required(&e.background_id, "background_id")?,
            }))
        })();
        self.w(label, "im", tool, args).await
    }

    /// 机器人撤回群消息（`chat +messages-recall-by-bot` → `bot/recall_robot_group_message`）。
    /// `process_query_keys` 是机器人发送时返回的 processQueryKey。
    pub async fn recall_as_bot(&self, robot_code: &str, group: &str, process_query_keys: impl StrList) -> ApiResult {
        let keys = uniq(process_query_keys.into_vec());
        let args = async {
            let rc = required(robot_code, "robot_code")?;
            if keys.is_empty() {
                return Err(DtError::validation("process_query_keys 不能为空"));
            }
            Ok(json!({ "robotCode": rc, "openConversationId": self.cid_of(group).await?, "processQueryKeys": keys }))
        }
        .await;
        self.w("recallAsBot", "bot", "recall_robot_group_message", args).await
    }

    /// 机器人撤回单聊消息（`chat +messages-batch-recall-by-bot` → `bot/batch_recall_robot_users_msg`）。
    pub async fn recall_as_bot_direct(&self, robot_code: &str, process_query_keys: impl StrList) -> ApiResult {
        let keys = uniq(process_query_keys.into_vec());
        let args = (|| {
            let rc = required(robot_code, "robot_code")?;
            if keys.is_empty() {
                return Err(DtError::validation("process_query_keys 不能为空"));
            }
            Ok(json!({ "robotCode": rc, "processQueryKeys": keys }))
        })();
        self.w("recallAsBotDirect", "bot", "batch_recall_robot_users_msg", args).await
    }

    /// 机器人在普通群里引用回复（`chat +messages-reply --as bot` → `bot/send_robot_group_message`）。
    pub async fn reply_as_bot(&self, robot_code: &str, message_id: &str, markdown: &str, opts: ReplyOptions) -> ApiResult {
        let opts = SendParams::from(opts);
        let args = async {
            let rc = required(robot_code, "robot_code")?;
            let mid = required(message_id, "message_id")?;
            if markdown.trim().is_empty() {
                return Err(DtError::validation("回复内容不能为空"));
            }
            let m = chat::exact_message(self.caller(), opts.conversation_id.as_deref(), &mid).await?;
            let sender = chat::sender_open_id_of(&m);
            if sender.is_empty() {
                return Err(DtError::validation("源消息缺少发送者 openDingTalkId，未回复"));
            }
            let ids = uniq(opts.at_open_dingtalk_ids.clone());
            let body = if ids.is_empty() && !opts.at_all {
                markdown.to_string()
            } else {
                // 机器人身份用 @id 形式（dws PrepareChatReplyMentions(user=false)）
                let mut t = markdown.to_string();
                for id in &ids {
                    if !t.contains(&format!("@{id}")) {
                        t = format!("@{id} {t}");
                    }
                }
                if opts.at_all && !t.contains("@all") {
                    t = format!("@all {t}");
                }
                t
            };
            Ok(json!({
                "robotCode": rc,
                "openConversationId": chat::conversation_id_of(&m),
                "msgKey": "sampleMarkdownDX",
                "title": opts.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| chat::default_title(markdown)),
                "markdown": body,
                "referenceOpenMessageId": mid,
                "srcMsgSendOpenDingTalkId": sender,
            }))
        }
        .await;
        self.write(
            WriteMeta::new("replyAsBot").input(markdown).to(json!({ "messageId": message_id })),
            "bot",
            "send_robot_group_message",
            args,
        )
        .await
    }

    /// 按 openTaskId 查发送状态（`chat +messages-query-send-status` → `im/query_message_send_status`）。只读。
    pub async fn get_message_send_status(&self, open_task_id: &str) -> ApiResult {
        const TOOL: &str = "im/query_message_send_status";
        let task = match required(open_task_id, "open_task_id") {
            Ok(t) => t,
            Err(e) => return read_fail(TOOL, e),
        };
        match self.caller().call("im", "query_message_send_status", json!({ "openTaskId": task })).await {
            Ok(d) => {
                let mut p = d.as_object().cloned().unwrap_or_default();
                let s = |keys: &[&str]| {
                    chatmsg::first(&d, keys)
                        .or_else(|| d.get("result").and_then(|r| chatmsg::first(r, keys)))
                        .map(chatmsg::scalar_string)
                        .unwrap_or_default()
                };
                let mid = s(&["openMessageId", "messageId", "msgId"]);
                let cid = s(&["openConversationId", "conversationId", "openCid"]);
                let tid = Some(s(&["openTaskId", "taskId"])).filter(|t| !t.is_empty()).unwrap_or(task);
                p.insert("contractVersion".into(), json!("im.message-send-status.v1"));
                p.insert("openTaskId".into(), json!(tid));
                let mut mref = Map::new();
                if !mid.is_empty() {
                    mref.insert("openMessageId".into(), json!(mid));
                }
                if !cid.is_empty() {
                    mref.insert("openConversationId".into(), json!(cid));
                }
                if !mref.is_empty() {
                    p.insert("messageRef".into(), Value::Object(mref));
                }
                p.insert("readyForMessageActions".into(), json!(!mid.is_empty() && !cid.is_empty()));
                ApiResult { ok: true, data: Some(Value::Object(p)), tool: Some(TOOL.into()), ..Default::default() }
            }
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 只拿消息资源（图片 / 视频 / 语音）的下载链接，不下载（`chat +messages-resource-url`）。只读。
    /// `resource_type` 可省略，由服务端判断。
    pub async fn get_resource_url(
        &self,
        resource_id: &str,
        conversation_id: &str,
        message_id: Option<&str>,
        resource_type: Option<&str>,
    ) -> ApiResult {
        const TOOL: &str = "im/get_resource_download_url";
        let args = (|| {
            let mut a = json!({
                "resourceId": required(resource_id, "resource_id")?,
                "openConversationId": required(conversation_id, "conversation_id")?,
            });
            if let Some(m) = message_id.filter(|m| !m.trim().is_empty()) {
                a["openMessageId"] = json!(m.trim());
            }
            if let Some(t) = resource_type.filter(|t| !t.trim().is_empty()) {
                a["resourceType"] = json!(t.trim());
            }
            Ok(a)
        })();
        match args {
            Ok(a) => self.read("im", "get_resource_download_url", a).await,
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 浏览消息里钉盘文件夹的内容（`chat +messages-resource-folder` → `im/list_message_resource_folder`）。只读。
    /// `folder` 可以是文件夹 ID，也可以是钉盘文件夹链接。
    pub async fn get_resource_folder(&self, folder: &str, recursive: bool) -> ApiResult {
        const TOOL: &str = "im/list_message_resource_folder";
        let f = match required(folder, "folder") {
            Ok(f) => normalize_folder_target(&f),
            Err(e) => return read_fail(TOOL, e),
        };
        let mut r = self
            .read("im", "list_message_resource_folder", json!({ "folder": f, "recursive": recursive }))
            .await;
        if let Some(d) = r.data.take() {
            // 有 complete 字段的那层才是业务载荷
            let inner = if d.get("complete").is_some() {
                d
            } else {
                ["result", "data"]
                    .iter()
                    .find_map(|k| d.get(*k).filter(|x| x.get("complete").is_some()).cloned())
                    .unwrap_or(d)
            };
            if inner.get("complete") == Some(&Value::Bool(false)) {
                r.ok = false;
                r.error = Some("文件夹内容不完整（complete=false），见 data".into());
            }
            r.data = Some(inner);
        }
        r
    }

    /* ================================================================ */
    /* 会话                                                             */
    /* ================================================================ */

    /// 会话免打扰 / 取消（`chat +conversation-mute` → `im/update_notification_off`）。
    pub async fn mute_conversation(&self, conversation_id: &str, mute: bool) -> ApiResult {
        let args = required(conversation_id, "conversation_id")
            .map(|c| json!({ "openConversationId": c, "cid": c, "mute": mute }));
        self.w(if mute { "muteConversation" } else { "unmuteConversation" }, "im", "update_notification_off", args)
            .await
    }

    /// 关闭 / 开启 @所有人 提醒（`chat +conversation-mute-at-all` → `im/update_at_all_notification_off`）。
    pub async fn mute_at_all(&self, conversation_id: &str, mute: bool) -> ApiResult {
        let args = required(conversation_id, "conversation_id").map(|c| json!({ "openConversationId": c, "mute": mute }));
        self.w("muteAtAll", "im", "update_at_all_notification_off", args).await
    }

    /// 关闭 / 开启红包提醒（`chat +conversation-mute-red-envelope` → `im/update_red_env_notification_off`）。
    pub async fn mute_red_envelope(&self, conversation_id: &str, mute: bool) -> ApiResult {
        let args = required(conversation_id, "conversation_id").map(|c| json!({ "openConversationId": c, "mute": mute }));
        self.w("muteRedEnvelope", "im", "update_red_env_notification_off", args).await
    }

    /// 标记会话未读（`chat +conversation-mark-unread` → `im/mark_conversation_unread`）。
    pub async fn mark_unread(&self, conversation_id: &str) -> ApiResult {
        self.cid_call("markUnread", "mark_conversation_unread", conversation_id).await
    }

    /// 清除一个会话的红点（`chat +conversation-clear-red-point` → `im/clear_conversation_red_point`）。
    pub async fn clear_red_point(&self, conversation_id: &str) -> ApiResult {
        self.cid_call("clearRedPoint", "clear_conversation_red_point", conversation_id).await
    }

    /// 清除所有会话的红点（`chat +conversation-clear-all-red-point` → `im/clear_all_red_point`）。
    pub async fn clear_all_red_points(&self) -> ApiResult {
        self.w("clearAllRedPoints", "im", "clear_all_red_point", Ok(json!({}))).await
    }

    /// 清空自己视角的聊天记录，**不可逆**（`chat +conversation-clear-messages` → `im/clear_conversation_messages`）。
    pub async fn clear_messages(&self, conversation_id: &str) -> ApiResult {
        self.cid_call("clearMessages", "clear_conversation_messages", conversation_id).await
    }

    /// 在会话列表中隐藏会话，收到新消息会重新出现（`chat +conversation-hide` → `im/hide_conversation`）。
    pub async fn hide_conversation(&self, conversation_id: &str) -> ApiResult {
        self.cid_call("hideConversation", "hide_conversation", conversation_id).await
    }

    async fn cid_call(&self, label: &str, tool: &str, cid: &str) -> ApiResult {
        let args = required(cid, "conversation_id").map(|c| json!({ "openConversationId": c, "cid": c }));
        self.w(label, "im", tool, args).await
    }

    /// 自定义会话分组列表（`chat +category-list` / `+feed-group-list` → `im/list_user_define_conv_categories`）。只读。
    pub async fn list_categories(&self) -> ApiResult {
        const TOOL: &str = "im/list_user_define_conv_categories";
        match self.caller().call("im", "list_user_define_conv_categories", json!({})).await {
            Ok(d) => match chatmsg::strict_collection(&d, &["categories", "categoryList", "list", "items"]) {
                Ok(rows) => {
                    let cats: Vec<Value> = rows
                        .iter()
                        .map(|c| {
                            json!({
                                "categoryId": chatmsg::first(c, &["categoryId", "id"]).cloned().unwrap_or(Value::Null),
                                "title": chatmsg::first_string(c, &["title", "name", "categoryName"]),
                            })
                        })
                        .collect();
                    let mut p = Map::new();
                    p.insert("count".into(), json!(cats.len()));
                    p.insert("categories".into(), Value::Array(cats));
                    finish(p, TOOL)
                }
                Err(e) => read_fail(TOOL, e),
            },
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 某个分组里的会话（`chat +category-list-conversations` / `+feed-group-list-item`
    /// → `im/list_conversations_by_category`）。只读；服务端不分页，报告还有后续页时 `ok=false`。
    pub async fn list_category_conversations(&self, category_id: i64, exclude_muted: bool) -> ApiResult {
        const TOOL: &str = "im/list_conversations_by_category";
        let mut a = json!({ "categoryId": category_id });
        if exclude_muted {
            a["excludeMuted"] = json!(true);
        }
        match self.caller().call("im", "list_conversations_by_category", a).await {
            Ok(d) => match chatmsg::strict_collection(&d, &["conversations", "conversationList", "list", "items"]) {
                Ok(rows) => {
                    let has_more = chatmsg::pagination(&d).has_more.unwrap_or(false);
                    let mut p = Map::new();
                    p.insert("count".into(), json!(rows.len()));
                    p.insert("conversations".into(), Value::Array(rows));
                    p.insert("complete".into(), json!(!has_more));
                    p.insert("hasMore".into(), json!(has_more));
                    if has_more {
                        p.insert(
                            "failures".into(),
                            json!([{ "stage": "pagination", "error": "会话分组仍有后续页，但下层未提供可执行的续页游标" }]),
                        );
                    }
                    finish(p, TOOL)
                }
                Err(e) => read_fail(TOOL, e),
            },
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 在分组里按会话 ID 精确查询多项（`chat +feed-group-query-item`）。只读。
    /// 分组列表里找不到的会话再用 `im/list_conv_categories_by_conv` 反查确认。
    pub async fn query_category(&self, category_id: i64, conversation_ids: impl StrList, exclude_muted: bool) -> ApiResult {
        const TOOL: &str = "im/list_conversations_by_category";
        let ids = uniq(conversation_ids.into_vec());
        if ids.is_empty() || ids.len() > 100 {
            return ApiResult::invalid("conversation_ids 去重后必须为 1-100 个");
        }
        let list = self.list_category_conversations(category_id, exclude_muted).await;
        let Some(d) = list.data.clone().filter(|_| list.ok) else {
            return list;
        };
        let rows = d["conversations"].as_array().cloned().unwrap_or_default();
        let id_of = |r: &Value| chatmsg::first_string(r, &["openConversationId", "conversationId", "cid"]);
        let mut items = Vec::new();
        let mut not_found = Vec::new();
        let mut unresolved = Vec::new();
        let mut failures = Vec::new();
        // 需要反查分组的会话（不在列表里且未过滤免打扰）一次性并发查询，下面按原顺序消费
        let lookups: Vec<&String> = if exclude_muted {
            Vec::new()
        } else {
            ids.iter().filter(|id| !rows.iter().any(|r| id_of(r) == **id)).collect()
        };
        let mut reverse: std::collections::HashMap<String, DtResult<Value>> = {
            use futures_util::StreamExt;
            futures_util::stream::iter(lookups.into_iter().map(|id| async move {
                let r = self
                    .caller()
                    .call("im", "list_conv_categories_by_conv", json!({ "openConversationId": id }))
                    .await;
                (id.clone(), r)
            }))
            .buffered(4)
            .collect()
            .await
        };
        for id in &ids {
            if let Some(r) = rows.iter().find(|r| id_of(r) == *id) {
                items.push(r.clone());
                continue;
            }
            if exclude_muted {
                // 过滤了免打扰后，缺失不能证明不在分组里
                unresolved.push(id.clone());
                failures.push(json!({ "id": id, "stage": "membership", "error": "excludeMuted 时无法证明成员关系缺失" }));
                continue;
            }
            let looked_up = reverse
                .remove(id)
                .unwrap_or_else(|| Err(DtError::api("分组反查结果缺失")));
            match looked_up {
                Ok(rev) => {
                    let cats = chatmsg::items_by_keys(&rev, &["categories", "categoryList", "items"]);
                    if cats.iter().any(|c| chatmsg::first(c, &["categoryId"]).map(chatmsg::scalar_string) == Some(category_id.to_string())) {
                        items.push(json!({ "openConversationId": id, "membershipVerified": true }));
                    } else {
                        not_found.push(id.clone());
                    }
                }
                Err(e) => {
                    unresolved.push(id.clone());
                    failures.push(json!({ "id": id, "stage": "membership", "error": e.to_string() }));
                }
            }
        }
        let mut p = Map::new();
        p.insert("requestedCount".into(), json!(ids.len()));
        p.insert("foundCount".into(), json!(items.len()));
        p.insert("items".into(), Value::Array(items));
        p.insert("notFoundCount".into(), json!(not_found.len()));
        p.insert("notFoundConversationIds".into(), json!(not_found));
        p.insert("unresolvedCount".into(), json!(unresolved.len()));
        p.insert("unresolvedConversationIds".into(), json!(unresolved));
        p.insert("complete".into(), json!(failures.is_empty()));
        p.insert("failedCount".into(), json!(failures.len()));
        p.insert("failures".into(), Value::Array(failures));
        finish(p, TOOL)
    }

    /// 创建会话分组（`chat +category-create` → `im/create_conv_category`）。
    pub async fn create_category(&self, title: &str) -> ApiResult {
        let args = required(title, "title").map(|t| json!({ "title": t }));
        self.w("categoryCreate", "im", "create_conv_category", args).await
    }

    /// 删除会话分组（`chat +category-delete` → `im/delete_conv_category`）。
    pub async fn delete_category(&self, category_id: i64) -> ApiResult {
        self.w("categoryDelete", "im", "delete_conv_category", Ok(json!({ "categoryId": category_id }))).await
    }

    /// 重命名会话分组（`chat +category-rename` → `im/rename_conv_category`）。
    pub async fn rename_category(&self, category_id: i64, title: &str) -> ApiResult {
        let args = required(title, "title").map(|t| json!({ "categoryId": category_id, "title": t }));
        self.w("categoryRename", "im", "rename_conv_category", args).await
    }

    /// 把会话加入分组（`chat +category-add-conversation` → `im/add_conv_to_categories`）。`group` 可传群名。
    pub async fn add_conversation_to_category(&self, group: &str, category_ids: &[i64]) -> ApiResult {
        self.category_move("categoryAdd", "add_conv_to_categories", group, category_ids).await
    }

    /// 把会话移出分组（`chat +category-remove-conversation` → `im/remove_conv_from_categories`）。
    pub async fn remove_conversation_from_category(&self, group: &str, category_ids: &[i64]) -> ApiResult {
        self.category_move("categoryRemove", "remove_conv_from_categories", group, category_ids).await
    }

    async fn category_move(&self, label: &str, tool: &str, group: &str, ids: &[i64]) -> ApiResult {
        let args = async {
            if ids.is_empty() {
                return Err(DtError::validation("category_ids 不能为空"));
            }
            Ok(json!({ "openConversationId": self.cid_of(group).await?, "categoryIds": ids }))
        }
        .await;
        self.w(label, "im", tool, args).await
    }

    /* ================================================================ */
    /* 群                                                               */
    /* ================================================================ */

    /// 按关键词搜群（`chat +chat-search` → `im/search_groups`），支持自动翻页。只读。
    pub async fn search_groups(&self, o: ChatSearchOptions) -> ApiResult {
        const TOOL: &str = "im/search_groups";
        let r = async {
            let size = o.limit.unwrap_or(20);
            if !(1..=100).contains(&size) {
                return Err(DtError::validation("limit 必须在 1-100 之间"));
            }
            let page_limit = o.page_limit.unwrap_or(50) as usize;
            if !(1..=500).contains(&page_limit) {
                return Err(DtError::validation("page_limit 必须在 1-500 之间"));
            }
            let gtype = match o.group_type.map(|g| g.as_str().to_string()) {
                None => None,
                Some(t) if ["INTERNAL", "EXTERNAL", "NORMAL"].contains(&t.as_str()) => Some(t),
                Some(_) => return Err(DtError::validation("group_type 只支持 INTERNAL / EXTERNAL / NORMAL")),
            };
            let pages = if o.page_all { page_limit } else { 1 };
            let mut cursor = o.cursor.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| "0".into());
            let mut seen_c = HashSet::from([cursor.clone()]);
            let mut seen = HashSet::new();
            let mut chats: Vec<Value> = Vec::new();
            let mut l = PageLedger::default();
            let mut next: Option<String> = None;
            while l.pages < pages {
                page_delay(o.page_delay_ms.unwrap_or(0), l.pages).await;
                let mut a = json!({ "keyword": o.query.trim(), "limit": size, "cursor": cursor });
                if o.exclude_muted {
                    a["excludeMuted"] = json!(true);
                }
                if let Some(t) = &gtype {
                    a["groupType"] = json!(t);
                }
                let data = match self.caller().call("im", "search_groups", a).await {
                    Ok(d) => d,
                    Err(e) if l.pages == 0 => return Err(e),
                    Err(e) => {
                        l.stop("read_failure", Some(json!({ "page": l.pages + 1, "stage": "read", "cursor": cursor, "error": e.to_string() })));
                        break;
                    }
                };
                l.pages += 1;
                let rows = chatmsg::strict_collection(&data, &["groups", "chats", "items", "list"])?;
                let n = rows.len();
                for c in rows {
                    let id = chatmsg::first_string(&c, &["openConversationId"]);
                    if id.is_empty() {
                        return Err(DtError::api("群搜索结果缺少稳定会话 ID"));
                    }
                    if seen.insert(id) {
                        chats.push(c);
                    }
                }
                let pg = chatmsg::pagination(&data);
                next = chatmsg::cursor_string(&pg.next_cursor);
                let has_more = match pg.has_more {
                    Some(h) => h,
                    None if next.is_some() => true,
                    None if n < size as usize => {
                        l.pagination_known = false;
                        l.complete = true;
                        l.stop("legacy_short_page", None);
                        break;
                    }
                    None => {
                        l.pagination_known = false;
                        l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "群搜索返回满页但缺少 hasMore/nextCursor，无法证明结果完整" })));
                        break;
                    }
                };
                l.has_more = has_more;
                if !has_more {
                    l.complete = true;
                    next = None;
                    l.stop("source_complete", None);
                    break;
                }
                let Some(c) = next.clone().filter(|c| !seen_c.contains(c)) else {
                    l.stop("pagination_error", Some(json!({ "page": l.pages, "stage": "pagination", "error": "hasMore=true 但 nextCursor 缺失或未前进" })));
                    break;
                };
                if !o.page_all {
                    l.stop("single_page", None);
                    break;
                }
                seen_c.insert(c.clone());
                cursor = c;
            }
            if o.page_all {
                l.after_loop(pages);
            }
            let mut p = Map::new();
            p.insert("query".into(), json!(o.query.trim()));
            p.insert("count".into(), json!(chats.len()));
            p.insert("chats".into(), Value::Array(chats));
            crate::history::ledger(&mut p, &l);
            p.insert("nextCursor".into(), json!(if l.has_more { next.unwrap_or_default() } else { String::new() }));
            Ok(finish(p, TOOL))
        }
        .await;
        r.unwrap_or_else(|e| read_fail(TOOL, e))
    }

    /// 按群号（数字 groupId）查群信息（`chat +chat-get-by-id` → `im/get_conv_info_by_group_id`）。只读。
    pub async fn get_group_by_id(&self, group_id: i64) -> ApiResult {
        self.read("im", "get_conv_info_by_group_id", json!({ "groupId": group_id })).await
    }

    /// 按 openDingTalkId 批量查群成员详情（`chat +chat-members-get` → `im/list_group_member_by_ids`）。只读。
    pub async fn get_group_members(&self, group: &str, open_dingtalk_ids: impl StrList) -> ApiResult {
        const TOOL: &str = "im/list_group_member_by_ids";
        let ids = uniq(open_dingtalk_ids.into_vec());
        let r = async {
            if ids.is_empty() {
                return Err(DtError::validation("open_dingtalk_ids 不能为空"));
            }
            if let Some(bad) = ids.iter().find(|i| !is_open_id(i)) {
                return Err(DtError::validation(format!("{bad} 不是 openDingTalkId")));
            }
            let cid = self.cid_of(group).await?;
            self.caller()
                .call("im", "list_group_member_by_ids", json!({ "openConversationId": cid, "cid": cid, "memberOpenDingTalkIds": ids }))
                .await
        }
        .await;
        match r {
            Ok(d) => ApiResult { ok: true, data: Some(d), tool: Some(TOOL.into()), ..Default::default() },
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 只拿群邀请链接，不发给任何人（`chat +chat-invite-url` → `im/get_group_invite_url`）。
    /// `expires_seconds`：有效秒数，省略用服务端默认。只读。
    pub async fn get_group_invite_url(&self, group: &str, expires_seconds: Option<u64>) -> ApiResult {
        const TOOL: &str = "im/get_group_invite_url";
        let cid = match self.cid_of(group).await {
            Ok(c) => c,
            Err(e) => return read_fail(TOOL, e),
        };
        let mut a = json!({ "openConversationId": cid, "cid": cid });
        if let Some(s) = expires_seconds {
            a["expiresSeconds"] = json!(s);
        }
        self.read("im", "get_group_invite_url", a).await
    }

    /// 我创建 / 管理的群（`chat +chat-list-mine` → `im/list_owned_or_admin_groups`）。只读。
    pub async fn list_my_chats(&self, o: ChatListMineOptions) -> ApiResult {
        const TOOL: &str = "im/list_owned_or_admin_groups";
        let mut a = json!({});
        if let Some(r) = o.role.as_deref().filter(|r| !r.trim().is_empty()) {
            a["roleFilter"] = json!(r.trim());
        }
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            a["limit"] = json!(l);
        }
        if o.exclude_muted {
            a["excludeMuted"] = json!(true);
        }
        match self.caller().call("im", "list_owned_or_admin_groups", a).await {
            Ok(d) => {
                let groups = project_rows(
                    &d,
                    &["groups", "groupList", "list", "items", "result", "conversations"],
                    &[
                        ("openConversationId", &["openConversationId", "conversationId", "openCid", "cid"]),
                        ("name", &["name", "groupName", "title", "conversationName"]),
                        ("role", &["role", "roleType", "memberRole"]),
                        ("ownerUserId", &["ownerUserId", "ownerId", "owner"]),
                    ],
                );
                let pg = chatmsg::pagination(&d);
                let mut p = Map::new();
                p.insert("count".into(), json!(groups.len()));
                p.insert("groups".into(), Value::Array(groups));
                if let Some(h) = pg.has_more {
                    p.insert("hasMore".into(), json!(h));
                }
                if let Some(c) = pg.next_cursor {
                    p.insert("nextCursor".into(), c);
                }
                finish(p, TOOL)
            }
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 入群申请记录（`chat +chat-list-join-requests` → `im/list_apply_join_group_records`）。只读。
    pub async fn list_join_requests(&self, limit: Option<u32>, cursor: Option<&str>) -> ApiResult {
        let mut a = json!({});
        if let Some(l) = limit.filter(|l| *l > 0) {
            a["limit"] = json!(l);
        }
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            a["cursor"] = json!(c);
        }
        self.read("im", "list_apply_join_group_records", a).await
    }

    /// 审批一条入群申请（`chat +chat-audit-join` → `im/audit_join_group`）。
    /// `applicant` / `inviter` 是 userId；`status` 原样透传（通过 / 拒绝 / 删除 / 忽略 / 拉黑对应的服务端取值）。
    pub async fn audit_join_request(&self, group: &str, item: &JoinAudit) -> ApiResult {
        let args = async {
            let mut a = json!({
                "openConversationId": self.cid_of(group).await?,
                "applyRecordId": item.apply_record_id,
                "applicantUid": required(&item.applicant, "applicant")?,
                "inviterUid": required(&item.inviter, "inviter")?,
                "status": required(&item.status, "status")?,
            });
            if let Some(d) = item.description.as_deref().filter(|d| !d.trim().is_empty()) {
                a["auditDescription"] = json!(d);
            }
            Ok(a)
        }
        .await;
        self.w("auditJoin", "im", "audit_join_group", args).await
    }

    /// 批量审批同一个群的入群申请，1-50 条（`chat +chat-batch-audit-join` → `im/batch_audit_join_group`）。
    /// `status` 只允许 `AuditApprove` / `AuditRefuse`；同批的申请人 / 邀请人必须统一用 userId 或统一用 openDingTalkId。
    pub async fn batch_audit_join_requests(&self, group: &str, items: &[JoinAudit]) -> ApiResult {
        let args = async {
            if items.is_empty() || items.len() > 50 {
                return Err(DtError::validation(format!("items 数量必须在 1-50 之间，当前 {}", items.len())));
            }
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            let mut path: Option<bool> = None;
            for (i, it) in items.iter().enumerate() {
                if it.status != "AuditApprove" && it.status != "AuditRefuse" {
                    return Err(DtError::validation(format!(
                        "items[{i}].status {:?} 不支持；批量审批只允许 AuditApprove（通过）或 AuditRefuse（拒绝）",
                        it.status
                    )));
                }
                if !seen.insert(it.apply_record_id) {
                    return Err(DtError::validation(format!("items[{i}].applyRecordId {} 重复", it.apply_record_id)));
                }
                let a = required(&it.applicant, &format!("items[{i}].applicant"))?;
                let v = required(&it.inviter, &format!("items[{i}].inviter"))?;
                let open = is_open_id(&a);
                if open != is_open_id(&v) {
                    return Err(DtError::validation(format!("items[{i}] 的申请人和邀请人必须同为 userId 或同为 openDingTalkId")));
                }
                if path.is_some_and(|p| p != open) {
                    return Err(DtError::validation(format!("items[{i}] 与 items[0] 的身份类型不一致；同批必须统一")));
                }
                path = Some(open);
                let (ka, kv) = if open {
                    ("applicantOpenDingTalkId", "inviterOpenDingTalkId")
                } else {
                    ("applicantUserId", "inviterUserId")
                };
                let mut m = json!({ "applyRecordId": it.apply_record_id, "status": it.status, ka: a, kv: v });
                if let Some(d) = it.description.as_deref().filter(|d| !d.trim().is_empty()) {
                    m["auditDescription"] = json!(d);
                }
                out.push(m);
            }
            Ok(json!({ "openConversationId": self.cid_of(group).await?, "items": out }))
        }
        .await;
        self.w("batchAuditJoin", "im", "batch_audit_join_group", args).await
    }

    /// 转让群主（`chat +chat-transfer-owner` → `im/transfer_group_owner`）。`new_owner` 是 userId 或 openDingTalkId。
    pub async fn transfer_group_owner(&self, group: &str, new_owner: &str) -> ApiResult {
        let args = async {
            let cid = self.cid_of(group).await?;
            let owner = required(new_owner, "new_owner")?;
            let mut a = json!({ "openConversationId": cid, "cid": cid });
            a[if is_open_id(&owner) { "newOwnerOpenDingTalkId" } else { "newOwnerUid" }] = json!(owner);
            Ok(a)
        }
        .await;
        self.w("transferOwner", "im", "transfer_group_owner", args).await
    }

    /// 退出群（`chat +chat-quit` → `im/quit_group`）。
    pub async fn quit_group(&self, group: &str) -> ApiResult {
        let args = self.cid_of(group).await.map(|c| json!({ "openConversationId": c }));
        self.w("quitGroup", "im", "quit_group", args).await
    }

    /// 解散群，**不可逆**，需要群主权限（`chat +chat-dismiss` → `im/dismiss_group`）。
    pub async fn dismiss_group(&self, group: &str) -> ApiResult {
        let args = self.cid_of(group).await.map(|c| json!({ "openConversationId": c }));
        self.w("dismissGroup", "im", "dismiss_group", args).await
    }

    /// 改群头像（`chat +chat-update-icon` → `im/update_group_icon`）。`icon_media_id` 是已上传图片的 mediaId。
    pub async fn update_group_icon(&self, group: &str, icon_media_id: &str) -> ApiResult {
        self.group_set("updateIcon", "update_group_icon", group, "iconMediaId", icon_media_id).await
    }

    /// 设置自己的群昵称（`chat +chat-update-nick` → `im/update_group_nick`）。
    pub async fn update_group_nick(&self, group: &str, nick: &str) -> ApiResult {
        self.group_set("updateNick", "update_group_nick", group, "nick", nick).await
    }

    /// 设置群备注，仅自己可见（`chat +chat-update-alias` → `im/update_user_group_alias`）。
    pub async fn update_group_alias(&self, group: &str, alias: &str) -> ApiResult {
        self.group_set("updateAlias", "update_user_group_alias", group, "aliasTitle", alias).await
    }

    /// 新成员入群可查看的历史消息范围（`chat +chat-set-history` → `im/update_show_history_msg_option`）。
    pub async fn set_group_history(&self, group: &str, option: &str) -> ApiResult {
        self.group_set("setHistory", "update_show_history_msg_option", group, "option", option).await
    }

    async fn group_set(&self, label: &str, tool: &str, group: &str, key: &str, value: &str) -> ApiResult {
        let args = async {
            let v = required(value, key)?;
            let mut a = json!({ "openConversationId": self.cid_of(group).await? });
            a[key] = json!(v);
            Ok(a)
        }
        .await;
        self.w(label, "im", tool, args).await
    }

    /// 更新群设置（`chat +chat-update-settings` → `im/update_group_settings`）。`setting_key` 与 `status` 原样透传。
    pub async fn update_group_settings(&self, group: &str, setting_key: &str, status: i64) -> ApiResult {
        let args = async {
            Ok(json!({ "openConversationId": self.cid_of(group).await?, "settingKey": required(setting_key, "setting_key")?, "status": status }))
        }
        .await;
        self.w("updateSettings", "im", "update_group_settings", args).await
    }

    /// 全员禁言 / 取消（`chat +chat-mute` → `im/set_group_mute`）。
    pub async fn mute_group(&self, group: &str, mute: bool) -> ApiResult {
        let args = self.cid_of(group).await.map(|c| json!({ "openConversationId": c, "mute": mute }));
        self.w(if mute { "muteGroup" } else { "unmuteGroup" }, "im", "set_group_mute", args).await
    }

    /// 指定成员禁言 / 解禁（`chat +chat-mute-member` → `im/set_group_member_mute_list`）。
    /// `users` 是 userId 或 openDingTalkId；userId 会经通讯录姓名 + 群成员列表唯一解析成 openDingTalkId。
    /// 禁言（`mute=true`）时 `mute_ms` 必填，如 3600000（1 小时）。
    pub async fn mute_group_members(&self, group: &str, users: impl StrList, mute: bool, mute_ms: Option<u64>) -> ApiResult {
        let users = users.into_vec();
        let args = async {
            if mute && mute_ms.unwrap_or(0) == 0 {
                return Err(DtError::validation("禁言时 mute_ms 必填（毫秒）"));
            }
            let cid = self.cid_of(group).await?;
            let (uids, mut oids) = split_ids(&users);
            if uids.is_empty() && oids.is_empty() {
                return Err(DtError::validation("users 不能为空"));
            }
            if !uids.is_empty() {
                oids.extend(self.mute_member_open_ids(&cid, &uids).await?);
            }
            let mut a = json!({ "openConversationId": cid, "cid": cid, "mute": mute, "openDingTalkIds": uniq(oids) });
            if mute {
                match mute_ms.filter(|m| *m > 0) {
                    Some(m) => a["muteTime"] = json!(m),
                    None => return Err(DtError::validation("禁言时 mute_ms 必填（毫秒）")),
                }
            }
            Ok(a)
        }
        .await;
        self.w(if mute { "muteMembers" } else { "unmuteMembers" }, "im", "set_group_member_mute_list", args).await
    }

    /// dws `resolveMuteMemberOpenIDs`：userId → 通讯录姓名 → 群里同名的唯一成员。
    async fn mute_member_open_ids(&self, cid: &str, uids: &[String]) -> DtResult<Vec<String>> {
        let contacts = self
            .caller()
            .call("contact", "get_user_info_by_user_ids", json!({ "user_id_list": uids }))
            .await
            .map_err(|e| DtError::api(format!("解析禁言成员 userId 失败: {e}")))?;
        let mut name_of = std::collections::HashMap::new();
        for it in chatmsg::items_by_keys(&contacts, &["result", "list", "items"]) {
            let emp = it.get("orgEmployeeModel").unwrap_or(&it);
            let uid = chatmsg::first_string(emp, &["orgUserId", "userId"]);
            if uids.contains(&uid) {
                name_of.insert(uid, chatmsg::first_string(emp, &["orgUserName", "name"]));
            }
        }
        for u in uids {
            if name_of.get(u).is_none_or(|n| n.trim().is_empty()) {
                return Err(DtError::resolution(format!("无法从通讯录解析 userId {u} 的姓名；请改传 openDingTalkId")));
            }
        }
        let mut by_name: std::collections::HashMap<String, Vec<String>> = Default::default();
        let mut cursor = "0".to_string();
        for page in 0..50 {
            let d = self
                .caller()
                .call("chat", "get_group_members", json!({ "openconversation_id": cid, "cursor": cursor }))
                .await
                .map_err(|e| DtError::api(format!("读取群成员以解析 userId 失败: {e}")))?;
            let res = d.get("result").unwrap_or(&d);
            for m in chatmsg::items_by_keys(res, &["list", "members", "items"]) {
                let name = chatmsg::first_string(&m, &["memberEmpName", "empName", "name"]);
                let oid = chatmsg::first_string(&m, &["openDingtalkId", "openDingTalkId", "memberDingtalkId"]);
                if !name.is_empty() && !oid.is_empty() {
                    let v = by_name.entry(name).or_default();
                    if !v.contains(&oid) {
                        v.push(oid);
                    }
                }
            }
            if res.get("hasMore").and_then(Value::as_bool) != Some(true) {
                break;
            }
            let next = chatmsg::first_string(res, &["nextCursor", "cursor"]);
            if next.is_empty() || next == cursor {
                return Err(DtError::api("群成员分页返回 hasMore=true 但缺少可继续的 cursor"));
            }
            if page == 49 {
                return Err(DtError::api("群成员超过 50 页，无法安全解析禁言目标"));
            }
            cursor = next;
        }
        uids.iter()
            .map(|u| {
                let n = &name_of[u];
                match by_name.get(n).map(Vec::as_slice) {
                    Some([one]) => Ok(one.clone()),
                    other => Err(DtError::resolution(format!(
                        "群内姓名 {n:?} 对应 {} 个成员，无法把 userId {u} 唯一解析；请直接传 openDingTalkId",
                        other.map_or(0, <[String]>::len)
                    ))),
                }
            })
            .collect()
    }

    /// 设置 / 取消群管理员（`chat +chat-set-admin` → `im/update_conv_member_roles`）。`users` 是 userId 或 openDingTalkId。
    pub async fn set_group_admin(&self, group: &str, users: impl StrList, admin: bool) -> ApiResult {
        let users = users.into_vec();
        let args = async {
            let (uids, oids) = split_ids(&users);
            if uids.is_empty() && oids.is_empty() {
                return Err(DtError::validation("users 不能为空"));
            }
            let mut a = json!({ "openConversationId": self.cid_of(group).await?, "admin": admin });
            if !uids.is_empty() {
                a["uids"] = json!(uids);
            }
            if !oids.is_empty() {
                a["openDingTalkIds"] = json!(oids);
            }
            Ok(a)
        }
        .await;
        self.w(if admin { "setAdmin" } else { "unsetAdmin" }, "im", "update_conv_member_roles", args).await
    }

    /// 群里的机器人（`chat +chat-bots` → `bot/list_group_bots`）。只读。
    pub async fn list_group_bots(&self, group: &str) -> ApiResult {
        const TOOL: &str = "bot/list_group_bots";
        let cid = match self.cid_of(group).await {
            Ok(c) => c,
            Err(e) => return read_fail(TOOL, e),
        };
        match self.caller().call("bot", "list_group_bots", json!({ "openConversationId": cid })).await {
            Ok(d) => {
                let bots = project_rows(
                    &d,
                    &["bots", "robots", "list", "items", "result"],
                    &[
                        ("openBotId", &["openBotId", "botId"]),
                        ("name", &["name", "robotName", "botName"]),
                        ("robotCode", &["robotCode"]),
                        ("openDingTalkId", &["openDingTalkId", "openDingtalkId"]),
                    ],
                );
                let mut p = Map::new();
                p.insert("count".into(), json!(bots.len()));
                p.insert("bots".into(), Value::Array(bots));
                finish(p, TOOL)
            }
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 从群里移除机器人（`chat +chat-remove-bot` → `bot/remove_robot_in_group`）。`open_bot_id` 来自 [`Self::list_group_bots`]。
    pub async fn remove_bot_from_group(&self, group: &str, open_bot_id: &str) -> ApiResult {
        let args = async {
            Ok(json!({ "openConversationId": self.cid_of(group).await?, "openBotId": required(open_bot_id, "open_bot_id")? }))
        }
        .await;
        self.w("removeBot", "bot", "remove_robot_in_group", args).await
    }

    /* ---------------- 群身份 ---------------- */

    /// 群身份列表（`chat +chat-role-list` → `im/list_custom_group_roles`）。只读。
    pub async fn list_group_roles(&self, group: &str) -> ApiResult {
        const TOOL: &str = "im/list_custom_group_roles";
        let cid = match self.cid_of(group).await {
            Ok(c) => c,
            Err(e) => return read_fail(TOOL, e),
        };
        match self.caller().call("im", "list_custom_group_roles", json!({ "openConversationId": cid })).await {
            Ok(d) => {
                let roles = project_rows(
                    &d,
                    &["roles", "list", "items", "result"],
                    &[("openRoleId", &["openRoleId", "roleId", "id"]), ("name", &["name", "roleName", "title"])],
                );
                let mut p = Map::new();
                p.insert("count".into(), json!(roles.len()));
                p.insert("roles".into(), Value::Array(roles));
                finish(p, TOOL)
            }
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 添加群身份（`chat +chat-role-add` → `im/add_custom_group_role`）。
    pub async fn add_group_role(&self, group: &str, name: &str) -> ApiResult {
        let args = async { Ok(json!({ "openConversationId": self.cid_of(group).await?, "name": required(name, "name")? })) }.await;
        self.w("roleAdd", "im", "add_custom_group_role", args).await
    }

    /// 改群身份名称（`chat +chat-role-update` → `im/update_custom_group_role`）。
    pub async fn update_group_role(&self, group: &str, open_role_id: &str, name: &str) -> ApiResult {
        let args = async {
            Ok(json!({ "openConversationId": self.cid_of(group).await?, "openRoleId": required(open_role_id, "open_role_id")?, "name": required(name, "name")? }))
        }
        .await;
        self.w("roleUpdate", "im", "update_custom_group_role", args).await
    }

    /// 删除群身份（`chat +chat-role-remove` → `im/remove_custom_group_role`）。
    pub async fn remove_group_role(&self, group: &str, open_role_id: &str) -> ApiResult {
        let args = async {
            Ok(json!({ "openConversationId": self.cid_of(group).await?, "openRoleId": required(open_role_id, "open_role_id")? }))
        }
        .await;
        self.w("roleRemove", "im", "remove_custom_group_role", args).await
    }

    /// 查询成员的群身份（`chat +chat-role-query-user` → `im/query_custom_user_roles`）。只读。
    pub async fn query_user_group_roles(&self, group: &str, user: &str) -> ApiResult {
        const TOOL: &str = "im/query_custom_user_roles";
        let args = async {
            let u = required(user, "user")?;
            let mut m = Map::new();
            m.insert("openConversationId".into(), json!(self.cid_of(group).await?));
            user_param(&mut m, &u);
            Ok(Value::Object(m))
        }
        .await;
        match args {
            Ok(a) => self.read("im", "query_custom_user_roles", a).await,
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 设置成员的群身份，**覆盖**该成员现有的全部群身份（`chat +chat-role-set-user` → `im/set_custom_user_roles`）。
    /// 写入后回读核对，回读结果与请求不一致时 `ok=false`。
    pub async fn set_user_group_role(&self, group: &str, user: &str, open_role_ids: impl StrList) -> ApiResult {
        self.role_user_write("set_custom_user_roles", group, user, uniq(open_role_ids.into_vec()), false).await
    }

    /// 移除成员的指定群身份（`chat +chat-role-remove-user` → `im/remove_custom_user_roles`），写入后回读核对。
    pub async fn remove_user_group_role(&self, group: &str, user: &str, open_role_ids: impl StrList) -> ApiResult {
        self.role_user_write("remove_custom_user_roles", group, user, uniq(open_role_ids.into_vec()), true).await
    }

    /// dws `verifyChatRoleUserWrite`。
    async fn role_user_write(&self, tool: &str, group: &str, user: &str, role_ids: Vec<String>, remove: bool) -> ApiResult {
        let prep = async {
            let u = required(user, "user")?;
            if role_ids.is_empty() {
                return Err(DtError::validation("open_role_ids 不能为空"));
            }
            let mut base = Map::new();
            base.insert("openConversationId".into(), json!(self.cid_of(group).await?));
            user_param(&mut base, &u);
            Ok(base)
        }
        .await;
        let base = match prep {
            Ok(b) => b,
            Err(e) => return self.w("roleUser", "im", tool, Err(e)).await,
        };
        let mut wa = base.clone();
        wa.insert("openRoleIds".into(), json!(role_ids));
        let mut r = self.w(if remove { "roleRemoveUser" } else { "roleSetUser" }, "im", tool, Ok(Value::Object(wa))).await;
        if !r.ok || r.dry_run {
            return r;
        }
        let write_result = r.data.clone().unwrap_or(Value::Null);
        let (current, known, err) = match self.caller().call("im", "query_custom_user_roles", Value::Object(base)).await {
            Ok(d) => {
                let (ids, k) = role_ids_of(&d);
                (ids, k, None)
            }
            Err(e) => (vec![], false, Some(e.to_string())),
        };
        let verified = known
            && if remove {
                role_ids.iter().all(|x| !current.contains(x))
            } else {
                let a: HashSet<&String> = role_ids.iter().collect();
                let b: HashSet<&String> = current.iter().collect();
                a == b
            };
        r.data = Some(json!({ "verified": verified, "requestedRoleIds": role_ids, "currentRoleIds": current, "writeResult": write_result }));
        if !verified {
            r.ok = false;
            r.error = Some(match err {
                Some(e) => format!("群身份写入已发出，但回读失败：{e}；不要盲目重试"),
                None if !known => "群身份写入已发出，但回读没有返回可识别的 openRoleId 列表".into(),
                None => "回读的成员群身份与请求后的预期状态不一致".into(),
            });
        }
        r
    }

    /* ---------------- 机器人 ---------------- */

    /// 搜索自己创建的机器人（`chat +bot-search` → `bot/search_my_robots`）。只读。`page` 从 1 开始。
    pub async fn search_my_bots(&self, name: Option<&str>, page: u32, size: Option<u32>) -> ApiResult {
        const TOOL: &str = "bot/search_my_robots";
        let mut a = json!({ "currentPage": page.max(1) });
        if let Some(s) = size.filter(|s| *s > 0) {
            a["pageSize"] = json!(s);
        }
        if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
            a["robotName"] = json!(n.trim());
        }
        match self.caller().call("bot", "search_my_robots", a).await {
            Ok(d) => {
                let robots = project_rows(
                    &d,
                    &["robots", "list", "items", "result", "data"],
                    &[("robotCode", &["robotCode"]), ("robotName", &["robotName", "name"]), ("status", &["status", "robotStatus"])],
                );
                let mut p = Map::new();
                p.insert("count".into(), json!(robots.len()));
                p.insert("robots".into(), Value::Array(robots));
                finish(p, TOOL)
            }
            Err(e) => read_fail(TOOL, e),
        }
    }

    /// 搜索全部可用的机器人，含他人 / 官方（`chat +bot-find` → `bot/search_bots`）。返回 openDingTalkId 可直接发单聊。只读。
    pub async fn find_bot(&self, keyword: &str, limit: Option<u32>, cursor: Option<&str>) -> ApiResult {
        const TOOL: &str = "bot/search_bots";
        let mut a = json!({ "keyword": keyword.trim() });
        if let Some(l) = limit.filter(|l| *l > 0) {
            a["limit"] = json!(l);
        }
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            a["cursor"] = json!(c);
        }
        match self.caller().call("bot", "search_bots", a).await {
            Ok(d) => {
                let bots = project_rows(
                    &d,
                    &["bots", "robots", "list", "items", "result"],
                    &[
                        ("openDingTalkId", &["openDingTalkId", "openDingtalkId"]),
                        ("name", &["name", "robotName", "botName"]),
                        ("robotCode", &["robotCode"]),
                    ],
                );
                let pg = chatmsg::pagination(&d);
                let mut p = Map::new();
                p.insert("count".into(), json!(bots.len()));
                p.insert("bots".into(), Value::Array(bots));
                if let Some(c) = pg.next_cursor {
                    p.insert("nextCursor".into(), c);
                }
                finish(p, TOOL)
            }
            Err(e) => read_fail(TOOL, e),
        }
    }
}

/// dws `NormalizeMessageResourceFolderTarget`：钉盘链接里取出文件夹 ID，其余原样返回。
pub fn normalize_folder_target(raw: &str) -> String {
    let raw = raw.trim();
    let Ok(u) = url::Url::parse(raw) else {
        return raw.to_string();
    };
    if u.host_str().is_none_or(str::is_empty) {
        return raw.to_string();
    }
    for key in ["dentryUuid", "fileId", "folderId", "nodeId"] {
        if let Some((_, v)) = u.query_pairs().find(|(k, v)| k == key && !v.trim().is_empty()) {
            return v.trim().to_string();
        }
    }
    let path = u.path();
    if let Some(rest) = path.strip_prefix("/i/nodes/") {
        if let Some(id) = rest.split('/').next().filter(|s| !s.trim().is_empty()) {
            return id.trim().to_string();
        }
    }
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    for w in segs.windows(2) {
        if (w[0] == "folder" || w[0] == "folders") && !w[1].trim().is_empty() {
            return w[1].trim().to_string();
        }
    }
    raw.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_target() {
        assert_eq!(normalize_folder_target(" abc "), "abc");
        assert_eq!(normalize_folder_target("https://alidocs.dingtalk.com/i/nodes/XYZ123?x=1"), "XYZ123");
        assert_eq!(normalize_folder_target("https://h.com/p?dentryUuid=D1&fileId=F"), "D1");
        assert_eq!(normalize_folder_target("https://h.com/a/folder/F9/b"), "F9");
    }

    #[test]
    fn role_ids_shapes() {
        assert_eq!(role_ids_of(&json!({ "result": { "roles": [{ "openRoleId": "r1" }, "r2", { "id": "r1" }] } })), (vec!["r1".into(), "r2".into()], true));
        assert_eq!(role_ids_of(&json!({ "result": { "openRoleId": "r9" } })), (vec!["r9".into()], true));
        assert_eq!(role_ids_of(&json!({ "result": { "x": 1 } })), (vec![], false));
        assert_eq!(role_ids_of(&json!({ "result": [] })), (vec![], true));
    }
}
