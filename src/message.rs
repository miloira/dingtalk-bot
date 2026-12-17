//! 入站事件归一化后的 [`Message`]，以及挂在它上面的便捷回复方法。

use crate::util::MutexExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, ReplyOptions, SendOptions, Target};

/// 事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageType {
    Message,
    Reaction,
    Read,
    Recall,
    Member,
    Other,
}

impl MessageType {
    pub fn as_str(&self) -> &'static str {
        match self {
            MessageType::Message => "message",
            MessageType::Reaction => "reaction",
            MessageType::Read => "read",
            MessageType::Recall => "recall",
            MessageType::Member => "member",
            MessageType::Other => "other",
        }
    }

    /// 按原始事件字段判断类型。
    pub fn classify(raw: &Value) -> MessageType {
        let present = |k: &str| raw.get(k).is_some_and(|v| !v.is_null());
        if present("reaction_name") || present("operation_type") {
            return MessageType::Reaction;
        }
        if truthy(raw.get("reader_open_dingtalk_id")) {
            return MessageType::Read;
        }
        if truthy(raw.get("recaller_open_dingtalk_id")) {
            return MessageType::Recall;
        }
        if raw.get("members").is_some_and(|v| v.is_array()) {
            return MessageType::Member;
        }
        let t = raw
            .get("type")
            .map(value_to_string)
            .unwrap_or_default()
            .to_lowercase();
        if t.contains("reaction") {
            return MessageType::Reaction;
        }
        if t.contains("read") {
            return MessageType::Read;
        }
        if t.contains("recall") {
            return MessageType::Recall;
        }
        if present("content") || t.contains("message") {
            return MessageType::Message;
        }
        MessageType::Other
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// 取第一个非空字符串字段。
fn first_str(raw: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match raw.get(*k) {
        Some(v) if truthy(Some(v)) => Some(value_to_string(v)),
        _ => None,
    })
}

fn first_value(raw: &Value, keys: &[&str]) -> Option<Value> {
    keys.iter()
        .find_map(|k| raw.get(*k).filter(|v| truthy(Some(v))).cloned())
}

/// 一条入站事件。处理链里以 `Arc<Message>` 传递，可变状态都用内部可变性。
pub struct Message {
    bot: DingTalkBot,
    /// 原始事件 JSON。
    pub raw: Value,
    /// 监听类型：all-direct / all-group / at-me / sender / group。
    pub kind: String,
    pub msg_type: MessageType,
    pub event_id: String,
    pub message_id: Option<String>,
    pub conversation_id: Option<String>,
    pub sender_id: Option<String>,
    /// 发送人昵称，取不到时为 senderId。
    pub sender: String,
    pub text: String,
    pub quoted: Option<Value>,
    pub forwarded: Option<Value>,
    pub time: Option<Value>,
    /// 群聊=Some(true)，单聊=Some(false)，无法判断（kind=sender）=None。
    pub is_group: Option<bool>,
    pub is_self: bool,
    captures: Mutex<Option<Vec<Option<String>>>>,
    replied: AtomicBool,
    state: Mutex<Map<String, Value>>,
    skip_reason: Mutex<Option<String>>,
    send_seq: AtomicU64,
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Message")
            .field("type", &self.msg_type)
            .field("event_id", &self.event_id)
            .field("sender", &self.sender)
            .field("text", &self.text)
            .finish()
    }
}

impl Message {
    pub fn new(bot: &DingTalkBot, raw: Value, kind: &str) -> Message {
        let msg_type = MessageType::classify(&raw);
        let sender_id = first_str(
            &raw,
            &[
                "sender_open_dingtalk_id",
                "operator_open_dingtalk_id",
                "reader_open_dingtalk_id",
                "recaller_open_dingtalk_id",
            ],
        );
        let event_id = first_str(&raw, &["event_id", "message_id"]).unwrap_or_else(|| {
            // 没有时间戳时用事件内容的哈希：同一事件重投得到同一个 ID，去重和回复幂等键才稳定
            // （当前时间每次都不同）
            let t = first_str(&raw, &["create_time"])
                .unwrap_or_else(|| crate::util::sha1_hex(&raw.to_string()));
            format!(
                "{}:{}",
                first_str(&raw, &["sender_open_dingtalk_id"]).unwrap_or_default(),
                t
            )
        });
        let sender = match raw.get("sender") {
            Some(Value::String(s)) if !s.is_empty() && s != "null" => s.clone(),
            _ => sender_id.clone().unwrap_or_default(),
        };
        let text = match raw.get("content") {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Object(o)) => match o
                .get("text")
                .filter(|v| !v.is_null())
                .or_else(|| o.get("content"))
            {
                Some(Value::String(s)) => s.trim().to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        let is_group = match kind {
            "all-group" | "group" | "at-me" => Some(true),
            "all-direct" => Some(false),
            _ => None,
        };
        let self_id = bot.self_open_id();
        let is_self = matches!((&self_id, &sender_id), (Some(a), Some(b)) if a == b);
        Message {
            bot: bot.clone(),
            message_id: first_str(&raw, &["message_id"]),
            conversation_id: first_str(&raw, &["conversation_id"]),
            quoted: first_value(&raw, &["quoted_message"]),
            forwarded: first_value(&raw, &["forward_messages"]),
            time: first_value(&raw, &["event_time", "create_time", "timestamp"]),
            kind: kind.to_string(),
            msg_type,
            event_id,
            sender_id,
            sender,
            text,
            is_group,
            is_self,
            raw,
            captures: Mutex::new(None),
            replied: AtomicBool::new(false),
            state: Mutex::new(Map::new()),
            skip_reason: Mutex::new(None),
            send_seq: AtomicU64::new(0),
        }
    }

    /// 所属的 bot。
    pub fn bot(&self) -> &DingTalkBot {
        &self.bot
    }

    /// hear() 正则命中时的捕获组（0 为整体匹配）。
    pub fn captures(&self) -> Option<Vec<Option<String>>> {
        self.captures.lock_ok().clone()
    }

    /// 第 i 个捕获组，未命中或不存在时返回空串。
    pub fn cap(&self, i: usize) -> String {
        self.captures
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.get(i).cloned().flatten())
            .unwrap_or_default()
    }

    pub(crate) fn set_captures(&self, caps: Option<Vec<Option<String>>>) {
        *self.captures.lock_ok() = caps;
    }

    /// 本条是否已成功回复（限流中间件用）。
    pub fn replied(&self) -> bool {
        self.replied.load(Ordering::SeqCst)
    }

    pub fn set_replied(&self) {
        self.replied.store(true, Ordering::SeqCst);
    }

    /// 中间件之间传值。
    pub fn state_get(&self, key: &str) -> Option<Value> {
        self.state.lock_ok().get(key).cloned()
    }

    pub fn state_set(&self, key: &str, value: Value) {
        self.state.lock_ok().insert(key.to_string(), value);
    }

    /// 中间件拦截时调用：记录原因，处理链结束后写一条 `dir=skip` 日志。
    pub fn skip(&self, reason: &str) {
        *self.skip_reason.lock_ok() = Some(reason.to_string());
    }

    pub fn skip_reason(&self) -> Option<String> {
        self.skip_reason.lock_ok().clone()
    }

    /// 幂等键：同一事件的第 n 次发送用同一个键，重复投递不会重发。
    fn next_key(&self) -> String {
        format!(
            "{}#{}",
            self.event_id,
            self.send_seq.fetch_add(1, Ordering::SeqCst)
        )
    }

    fn cid(&self) -> String {
        self.conversation_id.clone().unwrap_or_default()
    }

    fn sid(&self) -> String {
        self.sender_id.clone().unwrap_or_default()
    }

    fn mid(&self) -> String {
        self.message_id.clone().unwrap_or_default()
    }

    /// 回复目标：群聊 → 群；别人发的单聊 → 发送人；
    /// 自己发的单聊（发送人是自己）→ 按会话 ID 发回这个会话，避免发给自己。
    pub fn direct_target(&self) -> Option<Target> {
        match self.is_group {
            Some(true) => Some(Target::Group(self.cid())),
            Some(false) if self.is_self && !self.cid().is_empty() => {
                Some(Target::Group(self.cid()))
            }
            Some(false) => Some(Target::OpenDingTalkId(self.sid())),
            None => None,
        }
    }

    /// 回复到同一会话（普通消息，不引用）。单聊发给对方，群聊发到群。
    pub async fn reply(&self, text: &str) -> ApiResult {
        self.reply_with(text, SendOptions::default()).await
    }

    pub async fn reply_with(&self, text: &str, mut opts: SendOptions) -> ApiResult {
        let to = match self.direct_target() {
            Some(t) => t,
            // 会话类型未知 → 引用回复，会从源消息定位会话
            None => return self.quote_with(text, opts.into()).await,
        };
        if opts.key.is_none() {
            opts.key = Some(self.next_key());
        }
        let r = self.bot.send_text(&to, text, opts).await;
        if r.ok {
            self.set_replied();
        }
        r
    }

    pub async fn reply_markdown(&self, markdown: &str) -> ApiResult {
        self.reply_markdown_with(markdown, SendOptions::default())
            .await
    }

    pub async fn reply_markdown_with(&self, markdown: &str, mut opts: SendOptions) -> ApiResult {
        // 会话类型未知时：有会话 ID 就发回原会话（不能默认私聊发送人，群消息会被私聊回复）；
        // 没有会话 ID 才退回发送人，发送人是自己则无法确定目标
        let to = match self.direct_target() {
            Some(t) => t,
            None if !self.cid().is_empty() => Target::Group(self.cid()),
            None if !self.is_self && !self.sid().is_empty() => Target::OpenDingTalkId(self.sid()),
            None => return ApiResult::invalid("无法确定回复目标：缺少会话 ID 和发送人"),
        };
        if opts.key.is_none() {
            opts.key = Some(self.next_key());
        }
        let r = self.bot.send_markdown(&to, markdown, opts).await;
        if r.ok {
            self.set_replied();
        }
        r
    }

    /// 引用这条消息回复。
    pub async fn quote(&self, text: &str) -> ApiResult {
        self.quote_with(text, ReplyOptions::default()).await
    }

    pub async fn quote_with(&self, text: &str, mut opts: ReplyOptions) -> ApiResult {
        if opts.conversation_id.is_none() {
            opts.conversation_id = self.conversation_id.clone().filter(|c| !c.is_empty());
        }
        if opts.key.is_none() {
            opts.key = Some(self.next_key());
        }
        let r = self.bot.reply(&self.mid(), text, opts).await;
        if r.ok {
            self.set_replied();
        }
        r
    }

    pub async fn react(&self, emoji: &str) -> ApiResult {
        self.bot.add_reaction(&self.cid(), &self.mid(), emoji).await
    }

    pub async fn unreact(&self, emoji: &str) -> ApiResult {
        self.bot
            .remove_reaction(&self.cid(), &self.mid(), emoji)
            .await
    }

    pub async fn mark_read(&self) -> ApiResult {
        self.bot.mark_read(&self.cid(), &self.mid()).await
    }

    pub async fn forward_to(&self, dest_conversation_id: &str) -> ApiResult {
        self.bot
            .forward(&self.mid(), &self.cid(), dest_conversation_id)
            .await
    }

    /// 日志用的 JSON（不含 raw / state）。
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "type": self.msg_type.as_str(),
            "eventId": self.event_id,
            "messageId": self.message_id,
            "conversationId": self.conversation_id,
            "senderId": self.sender_id,
            "sender": self.sender,
            "text": self.text,
            "quoted": self.quoted,
            "forwarded": self.forwarded,
            "time": self.time,
            "isGroup": self.is_group,
            "isSelf": self.is_self,
            "match": self.captures(),
            "replied": self.replied(),
        })
    }
}
