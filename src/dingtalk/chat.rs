//! 聊天相关 MCP 工具的参数构造。
//!
//! 移植自 dws `internal/shortcut/chat`（unified_send.go、send_extensions.go、lark_alignment.go、
//! reply_extensions.go、chat_message.go、chat_conversation.go）、`internal/shortcut/smart`
//! 和 `internal/helpers/chat.go` 的 @ 占位符规则。
//!
//! 这里只做“目标解析 + 参数拼装”，真正的调用由上层通过 [`ToolCaller`] 完成，便于离线测试。

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::error::{DtError, DtResult};
use super::mcp::{claw_type, sanitize_text};
use super::resolver::{self, looks_like_open_dingtalk_id, Need};
use super::ToolCaller;

/// 发送目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// 单聊对方 openDingTalkId。
    OpenDingTalkId(String),
    /// 单聊对方 userId（staffId）。
    UserId(String),
    /// 群 openConversationId。
    Group(String),
    /// 按姓名唯一解析的单聊对象。
    UserQuery(String),
    /// 按群名唯一解析的群。
    ChatQuery(String),
}

impl Target {
    pub fn to_json(&self) -> Value {
        match self {
            Target::Group(v) => json!({ "group": v }),
            Target::OpenDingTalkId(v) => json!({ "openDingTalkId": v }),
            Target::UserId(v) => json!({ "userId": v }),
            Target::ChatQuery(v) => json!({ "chatQuery": v }),
            Target::UserQuery(v) => json!({ "userQuery": v }),
        }
    }
}

/// 解析后的 `send_personal_message` 目标字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTarget {
    Group(String),
    OpenDingTalkId(String),
    UserId(String),
}

impl ResolvedTarget {
    pub fn is_group(&self) -> bool {
        matches!(self, ResolvedTarget::Group(_))
    }

    /// 写进参数：`openConversationId` / `receiverOpenDingTalkId` / `receiverUserId`。
    pub fn apply(&self, args: &mut Map<String, Value>) {
        let (k, v) = match self {
            ResolvedTarget::Group(v) => ("openConversationId", v),
            ResolvedTarget::OpenDingTalkId(v) => ("receiverOpenDingTalkId", v),
            ResolvedTarget::UserId(v) => ("receiverUserId", v),
        };
        args.insert(k.into(), Value::String(v.clone()));
    }
}

/// `--user` 的 userId 直接作为 receiverUserId（服务端转换），D 格式值视作 openDingTalkId。
pub async fn resolve_target(caller: &dyn ToolCaller, t: &Target) -> DtResult<ResolvedTarget> {
    let nonempty = |v: &str, what: &str| {
        let v = v.trim();
        if v.is_empty() {
            Err(DtError::validation(format!("{what} 不能为空")))
        } else {
            Ok(v.to_string())
        }
    };
    Ok(match t {
        Target::Group(v) => ResolvedTarget::Group(nonempty(v, "群 openConversationId")?),
        // 显式 openDingTalkId 原样传给服务端（dws 会先做 D 格式校验；事件里拿到的 ID 直接可用）
        Target::OpenDingTalkId(v) => ResolvedTarget::OpenDingTalkId(nonempty(v, "openDingTalkId")?),
        Target::UserId(v) => {
            let v = nonempty(v, "userId")?;
            if looks_like_open_dingtalk_id(&v) {
                ResolvedTarget::OpenDingTalkId(v)
            } else {
                ResolvedTarget::UserId(v)
            }
        }
        Target::UserQuery(q) => {
            let u =
                resolver::resolve_user(caller, &nonempty(q, "姓名")?, Need::OpenDingTalkId).await?;
            ResolvedTarget::OpenDingTalkId(u.open_dingtalk_id)
        }
        Target::ChatQuery(q) => {
            let c = resolver::resolve_chat(caller, &nonempty(q, "群名")?).await?;
            ResolvedTarget::Group(c.open_conversation_id)
        }
    })
}

/// 需要 openDingTalkId 的消息类型（名片 / 群邀请 / 卡片）：userId 先查通讯录换成 openDingTalkId。
pub async fn resolve_target_open_id(
    caller: &dyn ToolCaller,
    t: &Target,
) -> DtResult<ResolvedTarget> {
    match resolve_target(caller, t).await? {
        ResolvedTarget::UserId(u) => Ok(ResolvedTarget::OpenDingTalkId(
            resolver::open_id_of_user_id(caller, &u).await?,
        )),
        other => Ok(other),
    }
}

/// 发送公共选项。
#[derive(Debug, Clone, Default)]
pub struct MsgOpts {
    /// AI 角标（`clawType`）。
    pub ai_tag: bool,
    /// 幂等键，原样作为 `uuid`。
    pub uuid: Option<String>,
    pub at_open_dingtalk_ids: Vec<String>,
    pub at_all: bool,
    /// markdown 标题；省略取正文首行前 40 字。
    pub title: Option<String>,
}

fn unique(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in ids {
        let i = i.trim();
        if !i.is_empty() && !out.iter().any(|x| x == i) {
            out.push(i.to_string());
        }
    }
    out
}

/// Go `json.Marshal(map)`：键按字母序，不转义 HTML（与 dws jsonutil 一致）。
fn inner_json(pairs: &[(&str, Value)]) -> String {
    let m: BTreeMap<&str, &Value> = pairs.iter().map(|(k, v)| (*k, v)).collect();
    serde_json::to_string(&m).unwrap()
}

/// dws `normalizeAtPlaceholders`（本人身份：`@id` → `<@id>`，已有 `<@id>` 保持不变）。
fn wrap_mentions(mut text: String, ids: &[String]) -> String {
    for id in ids {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let wrapped = format!("<@{id}>");
        let sentinel = format!("\u{0}DWS_AT_WRAPPED_{id}\u{0}");
        text = text.replace(&wrapped, &sentinel);
        text = text.replace(&format!("@{id}"), &wrapped);
        text = text.replace(&sentinel, &wrapped);
    }
    text
}

/// dws `NormalizeMessageMentions(text, ids, atAll, wrapAngle=true)`。
pub fn normalize_mentions(text: &str, ids: &[String], at_all: bool) -> String {
    let mut t = wrap_mentions(text.to_string(), ids);
    t = wrap_mentions(t, &["all".to_string()]);
    if at_all && !t.contains("<@all>") {
        t = format!("<@all> {t}");
    }
    t
}

/// 引用回复：缺失的 `<@id>` 占位符补在正文前（dws `addMissingCurrentUserMentionPlaceholders`）。
pub fn prepare_reply_mentions(text: &str, ids: &[String], at_all: bool) -> String {
    let mut t = normalize_mentions(text, ids, at_all);
    let missing: Vec<String> = ids
        .iter()
        .map(|i| format!("<@{}>", i.trim()))
        .filter(|p| !t.contains(p.as_str()))
        .collect();
    if !missing.is_empty() {
        t = format!("{} {t}", missing.join(" "));
    }
    t
}

/// markdown 默认标题：首行去空白后的前 40 个字符。
pub fn default_title(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .chars()
        .take(40)
        .collect()
}

fn base_args(msg_type: &str, content: String, o: &MsgOpts) -> Map<String, Value> {
    let mut a = Map::new();
    a.insert("msgType".into(), json!(msg_type));
    a.insert("content".into(), json!(content));
    if o.ai_tag {
        a.insert("clawType".into(), json!(claw_type()));
    }
    a
}

fn add_mentions_and_uuid(a: &mut Map<String, Value>, o: &MsgOpts, mentions: bool) {
    if mentions {
        let ids = unique(&o.at_open_dingtalk_ids);
        if !ids.is_empty() {
            a.insert("atOpenDingTalkIds".into(), json!(ids));
        }
        if o.at_all {
            a.insert("atAll".into(), json!(true));
        }
    }
    if let Some(k) = o.uuid.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        a.insert("uuid".into(), json!(k));
    }
}

/// `send_personal_message` 文本。
pub fn text_args(to: &ResolvedTarget, text: &str, o: &MsgOpts) -> DtResult<Value> {
    let ids = unique(&o.at_open_dingtalk_ids);
    validate_mentions(to, &ids, o.at_all)?;
    let body = normalize_mentions(&sanitize_text(text), &ids, o.at_all);
    let mut a = base_args("text", inner_json(&[("content", json!(body))]), o);
    to.apply(&mut a);
    add_mentions_and_uuid(&mut a, o, true);
    Ok(Value::Object(a))
}

/// `send_personal_message` markdown。
pub fn markdown_args(to: &ResolvedTarget, markdown: &str, o: &MsgOpts) -> DtResult<Value> {
    let ids = unique(&o.at_open_dingtalk_ids);
    validate_mentions(to, &ids, o.at_all)?;
    let raw = sanitize_text(markdown);
    let title = o
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_title(&raw));
    let body = if to.is_group() {
        normalize_mentions(&raw, &ids, o.at_all)
    } else {
        raw
    };
    let mut a = base_args(
        "markdown",
        inner_json(&[("text", json!(body)), ("title", json!(title))]),
        o,
    );
    to.apply(&mut a);
    add_mentions_and_uuid(&mut a, o, to.is_group());
    Ok(Value::Object(a))
}

/// 单聊不允许 @。
fn validate_mentions(to: &ResolvedTarget, ids: &[String], at_all: bool) -> DtResult<()> {
    if !to.is_group() && (!ids.is_empty() || at_all) {
        return Err(DtError::validation("单聊不支持 @ 成员 / @所有人"));
    }
    Ok(())
}

/// 已有 mediaId 的图片。
pub fn image_args(to: &ResolvedTarget, media_id: &str, o: &MsgOpts) -> Value {
    let mut a = base_args("image", inner_json(&[("mediaId", json!(media_id))]), o);
    to.apply(&mut a);
    add_mentions_and_uuid(&mut a, o, false);
    Value::Object(a)
}

/// 名片（`msgType: profile`）。`to` 必须已解析成群或 openDingTalkId。
pub fn contact_card_args(to: &ResolvedTarget, contact_open_id: &str, o: &MsgOpts) -> Value {
    let mut a = base_args(
        "profile",
        inner_json(&[("openDingTalkId", json!(contact_open_id))]),
        o,
    );
    to.apply(&mut a);
    add_mentions_and_uuid(&mut a, o, false);
    Value::Object(a)
}

/// 群邀请（`im/share_group_invite_url`）。
pub fn group_invite_args(
    to: &ResolvedTarget,
    share_chat_id: &str,
    expires_seconds: u64,
    uuid: Option<&str>,
) -> Value {
    let mut a = Map::new();
    a.insert("sourceOpenConversationId".into(), json!(share_chat_id));
    a.insert("expiresSeconds".into(), json!(expires_seconds));
    match to {
        ResolvedTarget::Group(g) => {
            a.insert("targetOpenConversationId".into(), json!(g));
        }
        ResolvedTarget::OpenDingTalkId(v) | ResolvedTarget::UserId(v) => {
            a.insert("receiverOpenDingTalkId".into(), json!(v));
        }
    }
    if let Some(k) = uuid.filter(|k| !k.trim().is_empty()) {
        a.insert("uuid".into(), json!(k.trim()));
    }
    Value::Object(a)
}

/// A2UI 卡片（`im/create_and_send_a2ui_card`）。`messages` 为数组，元素是 A2UI 消息对象或其 JSON 字符串。
pub fn a2ui_card_args(
    to: &ResolvedTarget,
    messages: &Value,
    summary: Option<&str>,
    support_forward: bool,
    o: &MsgOpts,
) -> DtResult<Value> {
    let arr = messages
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| DtError::validation("A2UI messages 必须是非空数组"))?;
    let msgs: Vec<String> = arr
        .iter()
        .map(|m| match m {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect();
    let summary = summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("互动卡片");
    let mut a = Map::new();
    a.insert("requestId".into(), json!(uuid::Uuid::new_v4().to_string()));
    a.insert("bizCardId".into(), json!(uuid::Uuid::new_v4().to_string()));
    a.insert("a2uiMessages".into(), json!(msgs));
    a.insert("summary".into(), json!(summary));
    a.insert("supportForward".into(), json!(support_forward));
    a.insert("protocolVersion".into(), json!("1.0"));
    a.insert("flowStatus".into(), json!("PROCESSING"));
    let ids = unique(&o.at_open_dingtalk_ids);
    if !ids.is_empty() {
        a.insert("atOpenDingTalkIds".into(), json!(ids));
    }
    if o.at_all {
        a.insert("atAll".into(), json!(true));
    }
    to.apply(&mut a);
    Ok(Value::Object(a))
}

/// `+broadcast` 的正文：`{"text":..,"title":..}`，标题与正文相同。
pub fn broadcast_args(to: &ResolvedTarget, text: &str, o: &MsgOpts) -> Value {
    let t = sanitize_text(text);
    let mut a = base_args(
        "markdown",
        inner_json(&[("text", json!(t)), ("title", json!(t))]),
        o,
    );
    to.apply(&mut a);
    Value::Object(a)
}

/* ------------------------------------------------------------------ */
/* 引用回复                                                            */
/* ------------------------------------------------------------------ */

/// 从各种列表响应里取消息对象数组（dws `shortcutMessageMaps`）。
pub fn message_maps(data: &Value) -> Vec<Value> {
    let mut scopes = vec![data];
    for k in ["result", "data"] {
        if let Some(n) = data.get(k).filter(|v| v.is_object()) {
            scopes.push(n);
        }
    }
    for s in scopes {
        for k in ["result", "data", "messages", "list", "items", "records"] {
            if let Some(Value::Array(a)) = s.get(k) {
                return a.iter().filter(|v| v.is_object()).cloned().collect();
            }
        }
    }
    vec![]
}

pub fn message_id_of(m: &Value) -> String {
    resolver::str_field(
        m,
        &[
            "openMessageId",
            "openMsgId",
            "messageId",
            "message_id",
            "msgId",
            "msg_id",
            "id",
        ],
    )
}

pub fn conversation_id_of(m: &Value) -> String {
    resolver::str_field(
        m,
        &[
            "openConversationId",
            "openconversationId",
            "conversationId",
            "openCid",
        ],
    )
}

pub fn sender_open_id_of(m: &Value) -> String {
    let direct = resolver::str_field(
        m,
        &[
            "senderOpenDingTalkId",
            "senderOpenDingtalkId",
            "senderOpenId",
        ],
    );
    if !direct.is_empty() {
        return direct;
    }
    for k in ["sender", "senderInfo", "senderUser"] {
        if let Some(v) = m.get(k) {
            if let Some(s) = resolver::find_scalar(v, &["openDingTalkId", "openDingtalkId"], 0) {
                return s;
            }
        }
    }
    String::new()
}

/// 用 `im/list_messages_by_ids` 精确定位源消息。
pub async fn exact_message(
    caller: &dyn ToolCaller,
    conversation_id: Option<&str>,
    message_id: &str,
) -> DtResult<Value> {
    let data = caller
        .call(
            "im",
            "list_messages_by_ids",
            json!({ "openMsgIds": [message_id] }),
        )
        .await?;
    pick_exact(&data, conversation_id, message_id)
}

/// 批量版 [`exact_message`]：每 50 个 ID 一次 `im/list_messages_by_ids`，
/// 逐个 ID 做与单条相同的校验，按输入顺序返回。某批请求失败时，该批每个 ID 都得到这个错误。
pub async fn exact_messages(
    caller: &dyn ToolCaller,
    conversation_id: Option<&str>,
    message_ids: &[String],
) -> Vec<DtResult<Value>> {
    let mut out = Vec::with_capacity(message_ids.len());
    for chunk in message_ids.chunks(50) {
        match caller
            .call("im", "list_messages_by_ids", json!({ "openMsgIds": chunk }))
            .await
        {
            Ok(data) => out.extend(chunk.iter().map(|id| pick_exact(&data, conversation_id, id))),
            Err(e) => out.extend(chunk.iter().map(|_| Err(e.clone()))),
        }
    }
    out
}

fn pick_exact(data: &Value, conversation_id: Option<&str>, message_id: &str) -> DtResult<Value> {
    let mut found: Option<Value> = None;
    for m in message_maps(data) {
        if message_id_of(&m) != message_id {
            continue;
        }
        let cid = conversation_id_of(&m);
        if cid.is_empty() || conversation_id.is_some_and(|c| !c.is_empty() && c != cid) {
            return Err(DtError::validation(
                "源消息所在会话与指定会话不一致，或服务端没有返回会话 ID",
            ));
        }
        if found.is_some() {
            return Err(DtError::validation(
                "消息 ID 返回了重复记录，无法确定源消息",
            ));
        }
        found = Some(m);
    }
    found.ok_or_else(|| DtError::validation(format!("找不到消息 {message_id}，未回复")))
}

/// 引用回复参数（`send_personal_message`，`msgType: reply`）。
pub fn reply_args(
    conversation_id: &str,
    message_id: &str,
    sender_open_id: &str,
    text: &str,
    o: &MsgOpts,
) -> Value {
    let ids = unique(&o.at_open_dingtalk_ids);
    let body = prepare_reply_mentions(&sanitize_text(text), &ids, o.at_all);
    let mut pairs: Vec<(&str, Value)> = vec![
        ("content", json!(body)),
        ("referenceOpenMessageId", json!(message_id)),
        ("replyMsgType", json!("text")),
        ("srcMsgSendOpenDingTalkId", json!(sender_open_id)),
    ];
    if !ids.is_empty() {
        pairs.push(("atOpenDingTalkIds", json!(ids)));
    }
    if o.at_all {
        pairs.push(("atAll", json!(true)));
    }
    let mut a = base_args("reply", inner_json(&pairs), o);
    a.insert("openConversationId".into(), json!(conversation_id));
    add_mentions_and_uuid(&mut a, o, true);
    Value::Object(a)
}

/* ------------------------------------------------------------------ */
/* 机器人 / Webhook                                                    */
/* ------------------------------------------------------------------ */

/// 企业机器人发群（`bot/send_robot_group_message`）。
pub fn bot_group_args(robot_code: &str, group: &str, title: &str, markdown: &str) -> Value {
    json!({
        "robotCode": robot_code,
        "title": title,
        "markdown": sanitize_text(markdown),
        "openConversationId": group,
    })
}

/// 企业机器人发单聊（`bot/batch_send_robot_msg_to_users`）。
pub fn bot_users_args(
    robot_code: &str,
    user_ids: &[String],
    open_ids: &[String],
    title: &str,
    markdown: &str,
) -> Value {
    let mut a = Map::new();
    a.insert("robotCode".into(), json!(robot_code));
    a.insert("title".into(), json!(title));
    a.insert("markdown".into(), json!(sanitize_text(markdown)));
    let u = unique(user_ids);
    if !u.is_empty() {
        a.insert("userIds".into(), json!(u));
    }
    let o = unique(open_ids);
    if !o.is_empty() {
        a.insert("openDingtalkIds".into(), json!(o));
    }
    Value::Object(a)
}

/// 自定义机器人 Webhook（`bot/send_message_by_custom_robot`）。
pub fn webhook_args(
    token: &str,
    title: &str,
    text: &str,
    at_user_ids: &[String],
    at_mobiles: &[String],
    at_all: bool,
) -> Value {
    let mut a = Map::new();
    a.insert("robotToken".into(), json!(token));
    a.insert("title".into(), json!(title));
    a.insert("text".into(), json!(sanitize_text(text)));
    let u = unique(at_user_ids);
    if !u.is_empty() {
        a.insert("atUserIds".into(), json!(u));
    }
    let m = unique(at_mobiles);
    if !m.is_empty() {
        a.insert("atMobiles".into(), json!(m));
    }
    if at_all {
        a.insert("isAtAll".into(), json!(true));
    }
    Value::Object(a)
}

/* ------------------------------------------------------------------ */
/* 读取类的时间格式                                                    */
/* ------------------------------------------------------------------ */

/// `YYYY-MM-DD HH:mm:ss`（东八区），dws 读会话消息 / 最近会话用的时间格式。
pub fn cn_time(t: chrono::DateTime<chrono::Utc>) -> String {
    let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
    t.with_timezone(&tz).format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 解析用户给的时间：RFC3339 / `YYYY-MM-DD HH:mm:ss` / `YYYY-MM-DD`（后两者按东八区）。
pub fn parse_user_time(s: &str) -> DtResult<chrono::DateTime<chrono::Utc>> {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone};
    let s = s.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&chrono::Utc));
    }
    let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
    if let Ok(n) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        if let Some(t) = tz.from_local_datetime(&n).single() {
            return Ok(t.with_timezone(&chrono::Utc));
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(t) = tz
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
            .single()
        {
            return Ok(t.with_timezone(&chrono::Utc));
        }
    }
    Err(DtError::validation(format!(
        "无法解析时间 {s:?}（支持 RFC3339、YYYY-MM-DD HH:mm:ss、YYYY-MM-DD）"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d_id() -> String {
        use base64::Engine;
        let enc = base64::engine::general_purpose::STANDARD.encode([7u8; 8]);
        format!(
            "D{}",
            enc.replace('i', "ii")
                .replace('+', "iP")
                .replace('/', "iS")
                .replace('=', "iE")
        )
    }

    #[test]
    fn text_to_open_id() {
        let id = d_id();
        let o = MsgOpts {
            ai_tag: false,
            uuid: Some("k1".into()),
            ..Default::default()
        };
        let a = text_args(&ResolvedTarget::OpenDingTalkId(id.clone()), "在吗\r\n", &o).unwrap();
        assert_eq!(
            a,
            json!({ "msgType": "text", "content": "{\"content\":\"在吗\\n\"}", "receiverOpenDingTalkId": id, "uuid": "k1" })
        );
    }

    #[test]
    fn text_group_mentions_and_ai_tag() {
        let id = d_id();
        let o = MsgOpts {
            ai_tag: true,
            at_open_dingtalk_ids: vec![id.clone(), id.clone()],
            at_all: true,
            ..Default::default()
        };
        let a = text_args(
            &ResolvedTarget::Group("cid1".into()),
            &format!("hi @{id}"),
            &o,
        )
        .unwrap();
        assert_eq!(a["clawType"], "openClaw");
        assert_eq!(a["openConversationId"], "cid1");
        assert_eq!(a["atOpenDingTalkIds"], json!([id.clone()]));
        assert_eq!(a["atAll"], true);
        let inner: Value = serde_json::from_str(a["content"].as_str().unwrap()).unwrap();
        assert_eq!(inner["content"], format!("<@all> hi <@{id}>"));
    }

    #[test]
    fn dm_rejects_mentions() {
        let o = MsgOpts {
            at_all: true,
            ..Default::default()
        };
        assert!(text_args(&ResolvedTarget::UserId("u1".into()), "x", &o).is_err());
    }

    #[test]
    fn markdown_title_and_key_order() {
        let a = markdown_args(
            &ResolvedTarget::UserId("007".into()),
            "\n  标题行  \n正文",
            &MsgOpts::default(),
        )
        .unwrap();
        assert_eq!(a["receiverUserId"], "007");
        assert_eq!(
            a["content"],
            "{\"text\":\"\\n  标题行  \\n正文\",\"title\":\"标题行\"}"
        );
        assert!(a.get("clawType").is_none());
    }

    #[test]
    fn reply_content() {
        let a = reply_args(
            "cid1",
            "m1",
            "Dsender",
            "ok",
            &MsgOpts {
                uuid: Some("u".into()),
                ..Default::default()
            },
        );
        assert_eq!(a["msgType"], "reply");
        assert_eq!(a["openConversationId"], "cid1");
        assert_eq!(
            a["content"],
            "{\"content\":\"ok\",\"referenceOpenMessageId\":\"m1\",\"replyMsgType\":\"text\",\"srcMsgSendOpenDingTalkId\":\"Dsender\"}"
        );
        assert_eq!(a["uuid"], "u");
    }

    #[test]
    fn mentions() {
        let ids = vec!["X".to_string()];
        assert_eq!(
            normalize_mentions("@X and <@X>", &ids, false),
            "<@X> and <@X>"
        );
        assert_eq!(normalize_mentions("@all hi", &[], true), "<@all> hi");
        assert_eq!(prepare_reply_mentions("hi", &ids, false), "<@X> hi");
    }

    #[test]
    fn message_helpers() {
        let d = json!({ "result": { "messages": [{ "openMsgId": "m1", "openCid": "cid9", "sender": { "openDingtalkId": "Dz" } }] } });
        let ms = message_maps(&d);
        assert_eq!(message_id_of(&ms[0]), "m1");
        assert_eq!(conversation_id_of(&ms[0]), "cid9");
        assert_eq!(sender_open_id_of(&ms[0]), "Dz");
    }

    #[test]
    fn times() {
        let t = parse_user_time("2026-01-02 03:04:05").unwrap();
        assert_eq!(cn_time(t), "2026-01-02 03:04:05");
        assert_eq!(
            cn_time(parse_user_time("2026-01-02").unwrap()),
            "2026-01-02 00:00:00"
        );
        assert!(parse_user_time("yesterday").is_err());
    }
}
