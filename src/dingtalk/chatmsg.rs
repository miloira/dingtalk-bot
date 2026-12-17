//! 消息字段读取、文本清洗、统一投影、资源引用、分页信息、补查（reaction / 话题回复）。
//!
//! 移植自 dws `internal/shortcut/chatmsg`（chatmsg.go、search.go）与
//! `internal/shortcut/chat/messages_mget.go`。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use super::error::{DtError, DtResult};
use super::ToolCaller;

pub const LIST_CONTRACT: &str = "im.message-list.v1";

/* ------------------------------------------------------------------ */
/* 字段读取                                                            */
/* ------------------------------------------------------------------ */

fn present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        _ => true,
    }
}

/// 第一个非 null、非空串的字段值。
pub fn first<'a>(m: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| m.get(*k).filter(|v| present(v)))
}

/// 标量 → 字符串（字符串去空白；数字按整数 / 原样）。
pub fn scalar_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

pub fn first_string(m: &Value, keys: &[&str]) -> String {
    first(m, keys).map(scalar_string).unwrap_or_default()
}

pub const MESSAGE_ID_KEYS: &[&str] = &[
    "openMessageId",
    "openMsgId",
    "messageId",
    "message_id",
    "msgId",
    "msg_id",
    "id",
];
pub const CONVERSATION_ID_KEYS: &[&str] = &[
    "openConversationId",
    "openconversation_id",
    "conversationId",
    "conversation_id",
    "chatId",
    "chat_id",
];
pub const THREAD_ID_KEYS: &[&str] = &[
    "openConvThreadId",
    "openConversationThreadId",
    "threadId",
    "thread_id",
    "topicId",
    "topic_id",
];

pub fn message_id(m: &Value) -> Option<&Value> {
    first(m, MESSAGE_ID_KEYS)
}

/// 去空白后的消息 ID 字符串（没有返回空串）。
pub fn stable_message_id(m: &Value) -> String {
    message_id(m).map(scalar_string).unwrap_or_default()
}

pub fn conversation_id(m: &Value) -> Option<&Value> {
    first(m, CONVERSATION_ID_KEYS)
}

pub fn thread_id(m: &Value) -> Option<&Value> {
    first(m, THREAD_ID_KEYS)
}

pub fn message_type(m: &Value) -> Option<&Value> {
    first(m, &["msgType", "messageType", "message_type", "type"])
}

pub fn sender_id(m: &Value) -> Option<Value> {
    for k in ["sender", "from", "senderUser"] {
        if let Some(o) = m.get(k).filter(|v| v.is_object()) {
            if let Some(v) = first(
                o,
                &[
                    "openDingTalkId",
                    "openDingtalkId",
                    "userId",
                    "senderId",
                    "id",
                ],
            ) {
                return Some(v.clone());
            }
        }
    }
    first(
        m,
        &[
            "senderOpenDingTalkId",
            "senderOpenDingtalkId",
            "senderUserId",
            "senderId",
            "sender_id",
            "senderStaffId",
            "openDingTalkId",
            "userId",
        ],
    )
    .cloned()
}

pub fn sender_type(m: &Value) -> Option<Value> {
    for k in ["sender", "from", "senderUser"] {
        if let Some(o) = m.get(k).filter(|v| v.is_object()) {
            if let Some(v) = first(o, &["senderType", "type", "entityType"]) {
                return Some(v.clone());
            }
        }
    }
    first(m, &["senderType", "sender_type", "fromType", "from_type"]).cloned()
}

/// 发送人显示名（dws `chatmsg.Sender`）。
pub fn sender_display(m: &Value) -> Option<Value> {
    for k in [
        "sender",
        "senderName",
        "senderNick",
        "nick",
        "senderStaffName",
        "userName",
        "name",
        "senderId",
        "senderStaffId",
        "senderOpenDingTalkId",
    ] {
        match m.get(k) {
            None | Some(Value::Null) => continue,
            Some(Value::String(s)) => {
                if s.is_empty() || s == "null" {
                    continue;
                }
                return Some(Value::String(s.clone()));
            }
            Some(Value::Object(o)) => {
                for nk in [
                    "name",
                    "nick",
                    "userName",
                    "staffName",
                    "displayName",
                    "senderName",
                ] {
                    if let Some(Value::String(s)) = o.get(nk) {
                        if !s.is_empty() {
                            return Some(Value::String(s.clone()));
                        }
                    }
                }
            }
            Some(other) => return Some(other.clone()),
        }
    }
    None
}

pub fn create_time(m: &Value) -> Option<&Value> {
    first(
        m,
        &[
            "createTime",
            "sendTime",
            "gmtCreate",
            "createAt",
            "timestamp",
            "time",
        ],
    )
}

pub fn update_time(m: &Value) -> Option<&Value> {
    let u = first(
        m,
        &["updateTime", "modifiedTime", "gmtModified", "editTime"],
    )?;
    if create_time(m) == Some(u) {
        None
    } else {
        Some(u)
    }
}

/// 正文（dws `chatmsg.Text`，已清洗）。
pub fn text(m: &Value) -> Option<String> {
    for k in [
        "text",
        "content",
        "msgContent",
        "message",
        "msg",
        "body",
        "plainText",
    ] {
        match m.get(k) {
            Some(Value::String(s)) if !s.trim().is_empty() => return Some(clean_text(s)),
            Some(Value::Object(o)) => {
                for nk in ["text", "content", "richText", "title", "value"] {
                    if let Some(Value::String(s)) = o.get(nk) {
                        if !s.trim().is_empty() {
                            return Some(clean_text(s));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// 是否是加密消息正文（SafeChat 密文）。
pub fn is_encrypted(s: &str) -> bool {
    static TRAILER: OnceLock<Regex> = OnceLock::new();
    let r = re(&TRAILER, r"\|\|\d+\|\|\d+\|\|\d+\s*$");
    let Some(m) = r.find(s) else { return false };
    let body = &s[..m.start()];
    body.len() >= 32
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c) || c.is_whitespace())
}

/// 清洗富文本 / 卡片正文（dws `CleanText`）。
pub fn clean_text(s: &str) -> String {
    if is_encrypted(s) {
        return "[加密消息，无法解码]".into();
    }
    if !s.contains('{') && !s.contains('[') {
        return s.to_string();
    }
    let mut out: Vec<String> = Vec::new();
    let mut rich = false;
    for line in s.lines() {
        let t = line.trim();
        if t.is_empty() || t == "empty" {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            if let Some(items) = v.get("items").and_then(Value::as_array) {
                let mut texts = Vec::new();
                for it in items {
                    let d = it.get("data").unwrap_or(it);
                    let txt = d
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim();
                    let url = d
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim();
                    let is_link =
                        it.get("type").and_then(Value::as_str) == Some("link") || !url.is_empty();
                    if is_link && !url.is_empty() {
                        texts.push(if txt.is_empty() {
                            url.to_string()
                        } else {
                            format!("{txt}（{url}）")
                        });
                    } else if !txt.is_empty() {
                        texts.push(txt.to_string());
                    }
                }
                if !texts.is_empty() {
                    rich = true;
                    out.push(texts.join(""));
                    continue;
                }
            }
            let is_deco = v.is_object()
                && ((v.get("previewUrl").is_some() && v.get("title").is_some())
                    || (v.get("autoLayout").is_some() && v.get("enableForward").is_some()));
            if is_deco {
                continue;
            }
        }
        out.push(t.to_string());
    }
    if !rich {
        return s.to_string();
    }
    out.join("\n")
}

/* ------------------------------------------------------------------ */
/* Reactions                                                           */
/* ------------------------------------------------------------------ */

/// `{counts:[{emoji,count}], details:[{emoji,replyUsers}]}`，没有 reaction 返回 None。
pub fn reactions(m: &Value) -> Option<Value> {
    let list = ["emotionReplyList", "reactionList", "reactions"]
        .iter()
        .find_map(|k| {
            m.get(*k)
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
        })?;
    let mut counts = Vec::new();
    let mut details = Vec::new();
    for e in list {
        if !e.is_object() {
            continue;
        }
        let emoji = first(
            e,
            &["emoji", "emojiName", "reactionType", "emotionName", "text"],
        )
        .cloned();
        let users = ["replyUsers", "users", "operators"]
            .iter()
            .find_map(|k| e.get(*k).and_then(Value::as_array))
            .cloned();
        let count = ["count", "replyCount", "reactionCount"]
            .iter()
            .find_map(|k| match e.get(*k) {
                Some(Value::Number(n)) => n.as_i64(),
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim().parse().ok(),
                _ => None,
            })
            .unwrap_or_else(|| users.as_ref().map(|u| u.len() as i64).unwrap_or(0));
        if emoji.is_none() && count == 0 && users.as_ref().is_none_or(|u| u.is_empty()) {
            continue;
        }
        let mut c = Map::new();
        if let Some(em) = &emoji {
            c.insert("emoji".into(), em.clone());
        }
        c.insert("count".into(), json!(count));
        counts.push(Value::Object(c));
        let mut d = Map::new();
        if let Some(em) = emoji {
            d.insert("emoji".into(), em);
        }
        if let Some(u) = users.filter(|u| !u.is_empty()) {
            d.insert("replyUsers".into(), Value::Array(u));
        }
        if !d.is_empty() {
            details.push(Value::Object(d));
        }
    }
    let mut out = Map::new();
    if !counts.is_empty() {
        out.insert("counts".into(), Value::Array(counts));
    }
    if !details.is_empty() {
        out.insert("details".into(), Value::Array(details));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/* ------------------------------------------------------------------ */
/* 资源引用                                                            */
/* ------------------------------------------------------------------ */

fn norm_key(k: &str) -> String {
    k.to_lowercase().replace(['_', '-'], "")
}

const NESTED_KEYS: &[&str] = &[
    "quotedmessage",
    "replymessage",
    "quoted",
    "replytomessage",
    "forwardmessages",
    "forwardedmessages",
    "forwarded",
];

fn media_dest(d: &str) -> Option<String> {
    let d = d.trim();
    let d = d.strip_prefix("mediaid:").unwrap_or(d);
    ((d.starts_with('@') || d.starts_with('$'))
        && !d.contains('/')
        && !d.contains('\\')
        && d.len() > 1)
        .then(|| d.to_string())
}

#[derive(Default)]
struct ResScan {
    media: BTreeSet<String>,
    files: BTreeSet<String>,
    names: HashMap<(String, String), (u8, String)>,
    content_types: HashMap<String, String>,
}

impl ResScan {
    fn name(&mut self, ty: &str, id: &str, prio: u8, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let k = (ty.to_string(), id.to_string());
        if self.names.get(&k).is_none_or(|(p, _)| *p < prio) {
            self.names.insert(k, (prio, name.to_string()));
        }
    }

    fn scan_text(&mut self, s: &str, depth: u8) {
        let t = s.trim();
        if (t.starts_with('{') || t.starts_with('[')) && depth < 16 {
            if let Ok(v) = serde_json::from_str::<Value>(t) {
                self.scan(&v, depth + 1);
                return;
            }
        }
        static MEDIA: OnceLock<Regex> = OnceLock::new();
        static FILE: OnceLock<Regex> = OnceLock::new();
        static FILE_NAME: OnceLock<Regex> = OnceLock::new();
        static MD_IMG: OnceLock<Regex> = OnceLock::new();
        for c in re(
            &MEDIA,
            r#"(?i)\bmedia[_-]?id\s*[:=]\s*["']?([^"'\s)\]}>,]+)"#,
        )
        .captures_iter(s)
        {
            self.media.insert(c[1].to_string());
        }
        for c in re(&FILE, r#"(?i)\bfile[_-]?id\s*[:=]\s*["']?([^"'\s)\]}>,]+)"#).captures_iter(s) {
            self.files.insert(c[1].to_string());
        }
        for c in re(
            &FILE_NAME,
            r#"(?i)\[文件\]\s*([^\r\n]*?)\s+file[_-]?id\s*[:=]\s*["']?([^"'\s)\]}>,]+)"#,
        )
        .captures_iter(s)
        {
            let (n, id) = (c[1].to_string(), c[2].to_string());
            self.name("fileId", &id, 1, &n);
        }
        for c in re(&MD_IMG, r#"!\[[^\]]*\]\(\s*<?([^)\s>]+)"#).captures_iter(s) {
            if let Some(d) = media_dest(&c[1]) {
                self.media.insert(d);
            }
        }
    }

    fn scan(&mut self, v: &Value, depth: u8) {
        if depth > 32 {
            return;
        }
        match v {
            Value::String(s) => self.scan_text(s, depth),
            Value::Array(a) => a.iter().for_each(|x| self.scan(x, depth + 1)),
            Value::Object(m) => {
                let mut direct_media = Vec::new();
                let mut direct_files = Vec::new();
                for (k, x) in m {
                    let nk = norm_key(k);
                    if NESTED_KEYS.contains(&nk.as_str()) {
                        continue;
                    }
                    if let Value::String(s) = x {
                        let s = s.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
                        if !s.is_empty() && nk == "mediaid" {
                            direct_media.push(s);
                            continue;
                        }
                        if !s.is_empty() && nk == "fileid" {
                            direct_files.push(s);
                            continue;
                        }
                    }
                    self.scan(x, depth + 1);
                }
                let rtype = first(
                    v,
                    &[
                        "resourceIdType",
                        "resource_id_type",
                        "resourceType",
                        "resource_type",
                    ],
                )
                .and_then(Value::as_str)
                .map(str::to_lowercase);
                if let Some(rid) = m
                    .get("resourceId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    match rtype.as_deref() {
                        Some("mediaid") => direct_media.push(rid.to_string()),
                        Some("fileid") => direct_files.push(rid.to_string()),
                        _ => {}
                    }
                    if let Some(ct) = m.get("resourceType").and_then(Value::as_str) {
                        let lc = ct.to_lowercase();
                        if !lc.is_empty() && lc != "mediaid" && lc != "fileid" {
                            self.content_types.insert(rid.to_string(), ct.to_string());
                        }
                    }
                }
                if m.get("type").and_then(Value::as_str) == Some("image") {
                    if let Some(u) = m
                        .get("data")
                        .and_then(|d| d.get("url"))
                        .and_then(Value::as_str)
                    {
                        if let Some(d) = media_dest(u) {
                            direct_media.push(d);
                        }
                    }
                }
                let envelope = m.contains_key("resourceId") && rtype.is_some();
                let name = m
                    .iter()
                    .find(|(k, _)| {
                        matches!(
                            norm_key(k).as_str(),
                            "filename" | "resourcename" | "originalfilename"
                        )
                    })
                    .and_then(|(_, v)| v.as_str())
                    .map(str::to_string)
                    .or_else(|| {
                        envelope
                            .then(|| m.get("name").and_then(Value::as_str).map(str::to_string))
                            .flatten()
                    });
                if let Some(n) = name {
                    if direct_media.len() == 1 && direct_files.is_empty() {
                        self.name("mediaId", &direct_media[0].clone(), 2, &n);
                    } else if direct_files.len() == 1 && direct_media.is_empty() {
                        self.name("fileId", &direct_files[0].clone(), 2, &n);
                    }
                }
                self.media.extend(direct_media);
                self.files.extend(direct_files);
            }
            _ => {}
        }
    }
}

fn resource_entry(ty: &str, id: &str, mid: &str, cid: &str, scan: &ResScan) -> Value {
    let mut e = Map::new();
    e.insert("type".into(), json!(ty));
    e.insert("resourceIdType".into(), json!(ty));
    e.insert("resourceId".into(), json!(id));
    if let Some((_, n)) = scan.names.get(&(ty.to_string(), id.to_string())) {
        e.insert("name".into(), json!(n));
    }
    if let Some(ct) = scan.content_types.get(id) {
        e.insert("contentType".into(), json!(ct));
    }
    let mut args = Map::new();
    args.insert("type".into(), json!(ty));
    args.insert("resource-id".into(), json!(id));
    let mut missing = Vec::new();
    if ty == "mediaId" {
        if mid.is_empty() {
            missing.push("message-id");
        } else {
            args.insert("message-id".into(), json!(mid));
        }
        if cid.is_empty() {
            missing.push("open-conversation-id");
        } else {
            args.insert("open-conversation-id".into(), json!(cid));
        }
    }
    e.insert(
        "download".into(),
        json!({ "shortcut": "+messages-resource-download", "arguments": args, "ready": missing.is_empty(), "missing": missing }),
    );
    Value::Object(e)
}

fn resources_with(m: &Value, inherit_cid: &str) -> Vec<Value> {
    let mut s = ResScan::default();
    s.scan(m, 0);
    let mid = stable_message_id(m);
    let mut cid = conversation_id(m).map(scalar_string).unwrap_or_default();
    if cid.is_empty() {
        cid = inherit_cid.to_string();
    }
    let mut out: Vec<Value> = s
        .media
        .iter()
        .map(|id| resource_entry("mediaId", id, &mid, &cid, &s))
        .collect();
    out.extend(
        s.files
            .iter()
            .map(|id| resource_entry("fileId", id, &mid, &cid, &s)),
    );
    out
}

/// 消息自身的资源（不进入引用 / 转发的子消息）。
pub fn resources(m: &Value) -> Vec<Value> {
    resources_with(m, "")
}

fn nested_messages(v: &Value) -> Vec<Value> {
    match v {
        Value::Object(_) => vec![v.clone()],
        Value::Array(a) => a.iter().flat_map(nested_messages).collect(),
        Value::String(s) => {
            let t = s.trim();
            if t.starts_with('{') || t.starts_with('[') {
                serde_json::from_str::<Value>(t)
                    .map(|x| nested_messages(&x))
                    .unwrap_or_default()
            } else {
                vec![]
            }
        }
        _ => vec![],
    }
}

fn resources_deep_inner(m: &Value, inherit: &str, depth: u8, out: &mut Vec<Value>) {
    if depth > 32 {
        return;
    }
    out.extend(resources_with(m, inherit));
    let cid = conversation_id(m)
        .map(scalar_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| inherit.to_string());
    if let Some(o) = m.as_object() {
        for (k, v) in o {
            if NESTED_KEYS.contains(&norm_key(k).as_str()) {
                for child in nested_messages(v) {
                    resources_deep_inner(&child, &cid, depth + 1, out);
                }
            }
        }
    }
}

/// 消息及其引用 / 转发子消息里的全部资源。
pub fn resources_deep(m: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    resources_deep_inner(m, "", 0, &mut out);
    out
}

/* ------------------------------------------------------------------ */
/* 投影                                                                */
/* ------------------------------------------------------------------ */

fn strip_resource_hint(t: &str) -> String {
    static HINT: OnceLock<Regex> = OnceLock::new();
    re(
        &HINT,
        r"\s*注意：如需下载使用dws\s+(?:chat message download-media|drive download)命令下载\s*",
    )
    .replace_all(t, "")
    .trim()
    .to_string()
}

fn project_quoted(q: &Value) -> Value {
    let mut o = Map::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v.filter(|v| !v.is_null()) {
            o.insert(k.into(), v);
        }
    };
    put("messageId", message_id(q).cloned());
    put("conversationId", conversation_id(q).cloned());
    put("threadId", thread_id(q).cloned());
    put("sender", sender_display(q));
    put("text", text(q).map(Value::String));
    put("createTime", create_time(q).cloned());
    put("messageType", message_type(q).cloned());
    put(
        "messageAiSendFlag",
        first(q, &["messageAiSendFlag"]).cloned(),
    );
    let r = resources_deep(q);
    if !r.is_empty() {
        o.insert("resourceRefs".into(), Value::Array(r));
    }
    Value::Object(o)
}

/// 统一消息投影（dws `ProjectMessageV1`）。
pub fn project_message(m: &Value, include_reactions: bool) -> Value {
    let mut o = Map::new();
    let refs = resources_deep(m);
    o.insert("sender".into(), sender_display(m).unwrap_or(Value::Null));
    let t = text(m).map(|t| {
        if refs.is_empty() {
            t
        } else {
            strip_resource_hint(&t)
        }
    });
    o.insert("text".into(), t.map(Value::String).unwrap_or(Value::Null));
    o.insert(
        "createTime".into(),
        create_time(m).cloned().unwrap_or(Value::Null),
    );
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v.filter(|v| !v.is_null()) {
            o.insert(k.into(), v);
        }
    };
    put("messageId", message_id(m).cloned());
    put("conversationId", conversation_id(m).cloned());
    put("threadId", thread_id(m).cloned());
    put("senderId", sender_id(m));
    put("senderType", sender_type(m));
    put("messageType", message_type(m).cloned());
    put(
        "messageAiSendFlag",
        first(m, &["messageAiSendFlag"]).cloned(),
    );
    put("updateTime", update_time(m).cloned());
    for k in ["contentDecrypted", "cryptoLayer", "dingKeyVersion"] {
        put(k, m.get(k).cloned());
    }
    if include_reactions {
        put("reactions", reactions(m));
    }
    if let Some(q) = ["quotedMessage", "replyMessage", "quoted", "replyToMessage"]
        .iter()
        .find_map(|k| m.get(*k).filter(|v| v.is_object()))
    {
        o.insert("quotedMessage".into(), project_quoted(q));
    }
    if !refs.is_empty() {
        o.insert("resourceRefs".into(), Value::Array(refs));
    }
    if let Some(Value::Array(f)) = m.get("forwardMessages") {
        let fw: Vec<Value> = f
            .iter()
            .filter(|x| x.is_object())
            .map(|x| project_message(x, include_reactions))
            .collect();
        if !fw.is_empty() {
            o.insert("forwarded".into(), Value::Array(fw));
        }
    }
    Value::Object(o)
}

/* ------------------------------------------------------------------ */
/* 列表 / 分页                                                          */
/* ------------------------------------------------------------------ */

fn scopes(data: &Value) -> Vec<&Value> {
    let mut s = vec![data];
    for k in ["result", "data"] {
        if let Some(n) = data.get(k).filter(|v| v.is_object()) {
            s.push(n);
        }
    }
    s
}

fn objects(a: &[Value]) -> Vec<Value> {
    a.iter().filter(|v| v.is_object()).cloned().collect()
}

/// 消息列表（dws `ListMessageItems`）。
pub fn list_message_items(data: &Value) -> Vec<Value> {
    items_by_keys(
        data,
        &["messages", "list", "items", "records", "data", "result"],
    )
}

/// 在 data / result / data 里按 keys 找第一个含对象的数组。
pub fn items_by_keys(data: &Value, keys: &[&str]) -> Vec<Value> {
    if let Some(a) = data.as_array() {
        return objects(a);
    }
    for s in scopes(data) {
        for k in keys {
            if let Some(Value::Array(a)) = s.get(*k) {
                let o = objects(a);
                if !o.is_empty() {
                    return o;
                }
            }
        }
    }
    vec![]
}

/// 必须显式存在的集合字段（dws `StrictChatCollection`）。
pub fn strict_collection(data: &Value, keys: &[&str]) -> DtResult<Vec<Value>> {
    let mut level = data;
    for _ in 0..8 {
        for k in keys {
            if let Some(v) = level.get(*k) {
                return match v {
                    Value::Array(a) if a.iter().all(Value::is_object) => Ok(a.clone()),
                    Value::Null => Ok(vec![]),
                    _ => Err(DtError::api(format!("下游集合字段 {k} 不是对象数组"))),
                };
            }
        }
        if let Some(Value::Array(a)) = level.get("result") {
            if a.iter().all(Value::is_object) {
                return Ok(a.clone());
            }
        }
        match level
            .get("result")
            .filter(|v| v.is_object())
            .or_else(|| level.get("data").filter(|v| v.is_object()))
        {
            Some(n) => level = n,
            None => break,
        }
    }
    Err(DtError::api("下游缺少明确的集合字段，无法判定结果为空"))
}

/// 分页信息（dws `chatmsg.Pagination`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageInfo {
    pub has_more: Option<bool>,
    pub next_cursor: Option<Value>,
}

fn cursor_present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty() && s.trim() != "0",
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

pub fn pagination(data: &Value) -> PageInfo {
    for s in scopes(data) {
        let has_more = ["hasMore", "has_more"]
            .iter()
            .find_map(|k| s.get(*k).and_then(Value::as_bool));
        let cur_key = [
            "nextCursor",
            "next_cursor",
            "nextToken",
            "next_token",
            "pageToken",
            "page_token",
        ]
        .iter()
        .find(|k| s.get(**k).is_some());
        if has_more.is_some() || cur_key.is_some() {
            return PageInfo {
                has_more,
                next_cursor: cur_key
                    .and_then(|k| s.get(*k))
                    .filter(|v| cursor_present(v))
                    .cloned(),
            };
        }
    }
    PageInfo::default()
}

/// 把游标转成字符串（"0"/空为 None）。
pub fn cursor_string(v: &Option<Value>) -> Option<String> {
    v.as_ref()
        .map(scalar_string)
        .filter(|s| !s.is_empty() && s != "0" && s != "<nil>" && s != "null")
}

/// 正整数毫秒游标。
pub fn cursor_ms(v: &Option<Value>) -> Option<i64> {
    match v.as_ref()? {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
    .filter(|x| *x > 0)
}

/// 毫秒 → RFC3339Nano（UTC）。
pub fn ms_to_rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

/// 搜索结果展开（dws `SearchItems`：conversationMessagesList 分组 → 平铺）。
pub fn search_items(data: &Value) -> Vec<Value> {
    let mut level = data;
    for _ in 0..8 {
        if let Some(Value::Array(groups)) = level.get("conversationMessagesList") {
            let mut out = Vec::new();
            for g in groups {
                let cid = g.get("openConversationId").cloned();
                for m in g
                    .get("messages")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                {
                    let Some(mut mm) = m.as_object().cloned() else {
                        continue;
                    };
                    if let Some(c) = &cid {
                        mm.entry("openConversationId").or_insert_with(|| c.clone());
                        mm.entry("searchContainerId").or_insert_with(|| c.clone());
                    }
                    if let Some(t) = g.get("title") {
                        mm.entry("conversationTitle").or_insert_with(|| t.clone());
                        mm.entry("conversationName").or_insert_with(|| t.clone());
                    }
                    if let Some(s) = g.get("singleChat") {
                        mm.entry("singleChat").or_insert_with(|| s.clone());
                    }
                    out.push(Value::Object(mm));
                }
            }
            return out;
        }
        match level.get("result").filter(|v| v.is_object()) {
            Some(n) => level = n,
            None => break,
        }
    }
    let direct = items_by_keys(
        data,
        &[
            "list",
            "messages",
            "messageList",
            "items",
            "data",
            "records",
            "result",
        ],
    );
    if !direct.is_empty() {
        return direct;
    }
    for s in scopes(data) {
        for k in [
            "list",
            "messages",
            "messageList",
            "items",
            "data",
            "records",
            "result",
        ] {
            if let Some(n) = s.get(k).filter(|v| v.is_object()) {
                let r = items_by_keys(
                    n,
                    &[
                        "list",
                        "messages",
                        "messageList",
                        "items",
                        "data",
                        "records",
                    ],
                );
                if !r.is_empty() {
                    return r;
                }
            }
        }
    }
    vec![]
}

/// mget / 补查响应集合（dws `mgetCollection`）：None = 形状未知。
pub fn mget_collection(data: &Value) -> Option<Vec<Value>> {
    if let Some(a) = data.as_array() {
        return a.iter().all(Value::is_object).then(|| a.clone());
    }
    for s in scopes(data) {
        for k in [
            "messages", "replies", "items", "list", "records", "result", "data",
        ] {
            if let Some(Value::Array(a)) = s.get(k) {
                return a.iter().all(Value::is_object).then(|| a.clone());
            }
        }
    }
    None
}

/// 空的消息列表载荷。
pub fn new_list_payload(rows: Vec<Value>) -> Map<String, Value> {
    let mut p = Map::new();
    p.insert("contractVersion".into(), json!(LIST_CONTRACT));
    p.insert("count".into(), json!(rows.len()));
    p.insert("messages".into(), Value::Array(rows));
    p.insert("pagesFetched".into(), json!(0));
    p.insert("paginationKnown".into(), json!(false));
    p.insert("complete".into(), json!(false));
    p.insert("hasMore".into(), json!(false));
    p.insert("failedCount".into(), json!(0));
    p.insert("failures".into(), json!([]));
    p.insert("partial".into(), json!(false));
    p.insert("truncated".into(), json!(false));
    p
}

/// 按创建时间稳定排序（不可解析的排最后）。
pub fn sort_by_create_time(rows: &mut [Value], asc: bool) {
    rows.sort_by(|a, b| {
        let ta = create_time(a).and_then(parse_time_ms);
        let tb = create_time(b).and_then(parse_time_ms);
        match (ta, tb) {
            (Some(x), Some(y)) => {
                if asc {
                    x.cmp(&y)
                } else {
                    y.cmp(&x)
                }
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
}

/// 消息时间 → 毫秒：时间字符串（RFC3339 / 东八区 `YYYY-MM-DD HH:mm:ss`）或整数（< 1e12 视为秒）。
pub fn parse_time_ms(v: &Value) -> Option<i64> {
    let int = |x: i64| {
        if x.abs() < 1_000_000_000_000 {
            x * 1000
        } else {
            x
        }
    };
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).map(int),
        Value::String(s) => {
            let s = s.trim();
            if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
                return Some(t.timestamp_millis());
            }
            let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
            for f in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M:%S%.f"] {
                if let Ok(n) = chrono::NaiveDateTime::parse_from_str(s, f) {
                    return n
                        .and_local_timezone(tz)
                        .single()
                        .map(|t| t.timestamp_millis());
                }
            }
            s.parse::<i64>().ok().map(int)
        }
        _ => None,
    }
}

/* ------------------------------------------------------------------ */
/* 补查                                                                */
/* ------------------------------------------------------------------ */

/// reaction 补查（`im/list_message_emotion_replies`，每批 20）。直接改写 rows 的 `emotionReplyList`。
/// 返回 (请求次数, 失败列表)。
pub async fn enrich_reactions(caller: &dyn ToolCaller, rows: &mut [Value]) -> (usize, Vec<Value>) {
    use futures_util::StreamExt;
    // 消息 ID → 行下标（保持首次出现顺序），避免对每个 ID 都扫一遍全部行
    let mut ids: Vec<String> = Vec::new();
    let mut idx: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        let id = stable_message_id(r);
        if id.is_empty() {
            continue;
        }
        idx.entry(id.clone())
            .or_insert_with(|| {
                ids.push(id);
                Vec::new()
            })
            .push(i);
    }
    let batches: Vec<&[String]> = ids.chunks(20).collect();
    // 各批互不依赖：最多 ENRICH_CONCURRENCY 个并发预取，结果仍按批次顺序处理；
    // 某批失败即停止（与串行时一致），未消费的预取随 stream 丢弃。
    let mut results = futures_util::stream::iter(batches.iter().map(|batch| {
        caller.call(
            "im",
            "list_message_emotion_replies",
            json!({ "openMessageIds": batch }),
        )
    }))
    .buffered(ENRICH_CONCURRENCY);
    let mut failures = Vec::new();
    let mut requests = 0;
    for batch in &batches {
        let Some(resp) = results.next().await else { break };
        requests += 1;
        let coll = resp.ok().as_ref().and_then(mget_collection);
        let Some(coll) = coll else {
            failures.push(json!({ "stage": "reaction", "messageIds": batch, "reason": "lookup_failed_or_unknown" }));
            break;
        };
        // 同一 ID 返回多条时取第一条（与 iter().find 一致）
        let mut by_id: HashMap<String, &Value> = HashMap::new();
        for x in &coll {
            by_id.entry(stable_message_id(x)).or_insert(x);
        }
        for id in batch.iter() {
            let Some(hit) = by_id.get(id) else {
                failures.push(
                    json!({ "stage": "reaction", "messageId": id, "reason": "not_returned" }),
                );
                continue;
            };
            let list = match hit.get("emotionReplyList") {
                Some(Value::Array(a)) if a.iter().all(Value::is_object) => Value::Array(a.clone()),
                Some(Value::Null) | None => json!([]),
                _ => {
                    failures.push(json!({ "stage": "reaction", "messageId": id, "reason": "response_shape_unknown" }));
                    continue;
                }
            };
            for &i in &idx[id] {
                if let Some(o) = rows[i].as_object_mut() {
                    o.insert("emotionReplyList".into(), list.clone());
                }
            }
        }
    }
    (requests, failures)
}

/// 补查时同时在途的只读请求数。
const ENRICH_CONCURRENCY: usize = 4;
pub const THREAD_PER_LIMIT: usize = 10;
pub const THREAD_TOTAL_LIMIT: usize = 500;
pub const THREAD_REQUEST_LIMIT: usize = 50;

/// 话题回复 + reaction 补查（dws `enrichMessagesMget`）。
/// 返回 (ledger, 消息 ID → 话题视图, 话题回复原始行)。
pub async fn enrich_details(
    caller: &dyn ToolCaller,
    rows: &mut [Value],
    no_threads: bool,
    no_reactions: bool,
) -> (Value, HashMap<String, Value>, Vec<Value>) {
    let mut failures: Vec<Value> = Vec::new();
    let mut views: HashMap<String, Value> = HashMap::new();
    let mut cache: HashMap<String, (Map<String, Value>, Vec<Value>)> = HashMap::new();
    let mut reply_rows: Vec<Value> = Vec::new();
    let mut thread_count = 0usize;
    let mut thread_requests = 0usize;
    let mut lookup_stopped = false;
    let mut complete = true;
    let mut thread_parents = 0usize;
    if !no_threads {
        use futures_util::StreamExt;
        // 预取：按首次出现顺序列出最多 THREAD_REQUEST_LIMIT 个话题，最多 ENRICH_CONCURRENCY 个并发请求。
        // 下面的循环仍按原顺序逐个消费结果，限额、遇错即停等逻辑不变；
        // 提前停止时未消费的预取随 stream 丢弃（都是只读请求）。
        let mut planned: Vec<(String, String, String)> = Vec::new();
        let mut planned_keys: HashSet<String> = HashSet::new();
        for r in rows.iter() {
            if planned.len() >= THREAD_REQUEST_LIMIT {
                break;
            }
            let Some(tid) = thread_id(r).map(scalar_string).filter(|s| !s.is_empty()) else {
                continue;
            };
            let cid = conversation_id(r).map(scalar_string).unwrap_or_default();
            let key = format!("{cid}\0{tid}");
            if !cid.is_empty() && planned_keys.insert(key.clone()) {
                planned.push((key, cid, tid));
            }
        }
        let fetch = |cid: &str, tid: &str| {
            caller.call(
                "chat",
                "list_topic_replies",
                json!({ "openconversationId": cid, "topicId": tid, "pageSize": THREAD_PER_LIMIT, "forward": false }),
            )
        };
        let mut prefetch = futures_util::stream::iter(
            planned
                .iter()
                .map(|(k, c, t)| {
                    let f = fetch(c, t);
                    async move { (k.clone(), f.await) }
                })
                .collect::<Vec<_>>(),
        )
        .buffered(ENRICH_CONCURRENCY);
        let mut consumed: HashSet<String> = HashSet::new();
        for r in rows.iter() {
            let Some(tid) = thread_id(r).map(scalar_string).filter(|s| !s.is_empty()) else {
                continue;
            };
            let mid = stable_message_id(r);
            let cid = conversation_id(r).map(scalar_string).unwrap_or_default();
            let key = format!("{cid}\0{tid}");
            if let Some((v, _)) = cache.get(&key) {
                views.insert(mid, Value::Object(v.clone()));
                continue;
            }
            let mut view = Map::new();
            view.insert("threadId".into(), json!(tid));
            view.insert("conversationId".into(), json!(cid));
            view.insert("complete".into(), json!(false));
            view.insert("replies".into(), json!([]));
            view.insert("limit".into(), json!(THREAD_PER_LIMIT));
            if cid.is_empty() {
                failures.push(json!({ "stage": "thread", "messageId": mid, "reason": "conversation_missing" }));
                cache.insert(key, (view.clone(), vec![]));
                views.insert(mid, Value::Object(view));
                continue;
            }
            if thread_count >= THREAD_TOTAL_LIMIT || thread_requests >= THREAD_REQUEST_LIMIT {
                view.insert("stopReason".into(), json!("total_limit"));
                complete = false;
                views.insert(mid, Value::Object(view));
                continue;
            }
            thread_requests += 1;
            // 首次请求某话题时取预取结果（顺序与预取一致）；同一话题再次请求（上次响应形状未知、未缓存）时直接调用
            let resp = if planned_keys.contains(&key) && consumed.insert(key.clone()) {
                match prefetch.next().await {
                    Some((k, r)) if k == key => r,
                    _ => fetch(&cid, &tid).await,
                }
            } else {
                fetch(&cid, &tid).await
            };
            let data = match resp {
                Ok(d) => d,
                Err(e) => {
                    failures.push(json!({ "stage": "thread", "messageId": mid, "reason": "lookup_failed", "error": e.to_string() }));
                    lookup_stopped = true;
                    views.insert(mid, Value::Object(view));
                    break;
                }
            };
            let Some(coll) = mget_collection(&data) else {
                failures.push(json!({ "stage": "thread", "messageId": mid, "reason": "response_shape_unknown" }));
                views.insert(mid, Value::Object(view));
                continue;
            };
            let page = pagination(&data);
            view.insert("paginationKnown".into(), json!(page.has_more.is_some()));
            view.insert("hasMore".into(), json!(page.has_more.unwrap_or(false)));
            if page.has_more == Some(true) {
                if let Some(c) = &page.next_cursor {
                    view.insert("nextCursor".into(), c.clone());
                }
            }
            let cap = THREAD_PER_LIMIT.min(THREAD_TOTAL_LIMIT - thread_count);
            let overflow = coll.len() > cap;
            let mut vcomplete = page.has_more == Some(false) && !overflow;
            let mut seen = HashSet::new();
            let mut replies = Vec::new();
            for mut rep in coll.into_iter().take(cap) {
                let rid = stable_message_id(&rep);
                let rcid = conversation_id(&rep).map(scalar_string).unwrap_or_default();
                let rtid = thread_id(&rep).map(scalar_string).unwrap_or_default();
                if rid.is_empty()
                    || (!rcid.is_empty() && rcid != cid)
                    || (!rtid.is_empty() && rtid != tid)
                {
                    failures.push(json!({ "stage": "thread", "messageId": mid, "reason": "reply_identity_mismatch" }));
                    vcomplete = false;
                    continue;
                }
                if !seen.insert(rid) {
                    continue;
                }
                if rcid.is_empty() {
                    if let Some(o) = rep.as_object_mut() {
                        o.insert("openConversationId".into(), json!(cid));
                    }
                }
                replies.push(rep);
            }
            if !vcomplete {
                view.insert("stopReason".into(), json!("bounded_or_unknown"));
                complete = false;
            }
            view.insert("complete".into(), json!(vcomplete));
            thread_count += replies.len();
            if !replies.is_empty() {
                thread_parents += 1;
            }
            reply_rows.extend(replies.iter().cloned());
            cache.insert(key, (view.clone(), replies));
            views.insert(mid, Value::Object(view));
        }
    }
    let mut reaction_requests = 0;
    let mut enriched: HashSet<String> = HashSet::new();
    if !no_reactions && !lookup_stopped {
        let (req, f) = enrich_reactions(caller, rows).await;
        reaction_requests += req;
        let failed: HashSet<String> = f
            .iter()
            .filter_map(|x| {
                x.get("messageId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        let batch_failed = f.iter().any(|x| x.get("messageIds").is_some());
        if !batch_failed {
            enriched.extend(
                rows.iter()
                    .map(stable_message_id)
                    .filter(|i| !i.is_empty() && !failed.contains(i)),
            );
        }
        failures.extend(f);
        if !reply_rows.is_empty() {
            let (req, f) = enrich_reactions(caller, &mut reply_rows).await;
            reaction_requests += req;
            failures.extend(f);
        }
    }
    // 回复投影进视图
    for v in views.values_mut() {
        let tid = v
            .get("threadId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let cid = v
            .get("conversationId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let replies: Vec<Value> = reply_rows
            .iter()
            .filter(|r| {
                conversation_id(r).map(scalar_string).unwrap_or_default() == cid
                    && thread_id(r)
                        .map(scalar_string)
                        .is_none_or(|t| t.is_empty() || t == tid)
            })
            .filter(|r| {
                cache.get(&format!("{cid}\0{tid}")).is_some_and(|(_, rs)| {
                    rs.iter()
                        .any(|x| stable_message_id(x) == stable_message_id(r))
                })
            })
            .map(|r| project_message(r, !no_reactions))
            .collect();
        if let Some(o) = v.as_object_mut() {
            o.insert("replies".into(), Value::Array(replies));
        }
    }
    if !failures.is_empty() {
        complete = false;
    }
    let mut ledger = json!({
        "complete": complete,
        "enrichedCount": enriched.len() + thread_parents,
        "reactionRequests": reaction_requests,
        "threadRequests": thread_requests,
        "threadReplyCount": thread_count,
        "reactionSkipped": no_reactions,
        "threadSkipped": no_threads,
        "threadPerLimit": THREAD_PER_LIMIT,
        "threadTotalLimit": THREAD_TOTAL_LIMIT,
        "threadRequestLimit": THREAD_REQUEST_LIMIT,
        "failedCount": failures.len(),
        "failures": failures,
    });
    if lookup_stopped {
        ledger["stopReason"] = json!("lookup_failed");
    }
    (ledger, views, reply_rows)
}

/// 去重合并：按消息 ID 保留第一条，空 ID 总保留。
pub fn dedupe_by_id(seen: &mut HashSet<String>, rows: Vec<Value>) -> Vec<Value> {
    rows.into_iter()
        .filter(|r| {
            let id = stable_message_id(r);
            id.is_empty() || seen.insert(id)
        })
        .collect()
}

/// 键排序的对象（输出用）。
pub fn sorted(m: Map<String, Value>) -> Value {
    let b: BTreeMap<String, Value> = m.into_iter().collect();
    Value::Object(b.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct BatchCaller {
        calls: std::sync::Mutex<Vec<Vec<String>>>,
        fail_batch: Option<usize>,
    }

    impl ToolCaller for BatchCaller {
        fn call(&self, _p: &str, _t: &str, args: Value) -> super::super::ToolFuture {
            let ids: Vec<String> = args["openMessageIds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            let n = {
                let mut c = self.calls.lock().unwrap();
                c.push(ids.clone());
                c.len() - 1
            };
            let fail = self.fail_batch == Some(n);
            Box::pin(async move {
                if fail {
                    return Err(DtError::api("boom"));
                }
                let items: Vec<Value> = ids
                    .iter()
                    .map(|i| json!({ "openMessageId": i, "emotionReplyList": [{ "emotion": i }] }))
                    .collect();
                Ok(json!({ "result": items }))
            })
        }
    }

    fn reaction_rows(n: usize) -> Vec<Value> {
        // 每个 ID 出现两次，验证同 ID 的多行都会被回填
        (0..n)
            .flat_map(|i| [json!({ "openMessageId": format!("m{i}") }), json!({ "openMessageId": format!("m{i}") })])
            .collect()
    }

    #[tokio::test]
    async fn enrich_reactions_fills_all_batches_in_order() {
        let c = BatchCaller { calls: Default::default(), fail_batch: None };
        let mut rows = reaction_rows(45);
        let (req, fails) = enrich_reactions(&c, &mut rows).await;
        assert_eq!(req, 3);
        assert!(fails.is_empty(), "{fails:?}");
        let sizes: Vec<usize> = c.calls.lock().unwrap().iter().map(Vec::len).collect();
        assert_eq!(sizes, [20, 20, 5]);
        for r in &rows {
            let id = r["openMessageId"].as_str().unwrap();
            assert_eq!(r["emotionReplyList"][0]["emotion"], id);
        }
    }

    #[tokio::test]
    async fn enrich_reactions_stops_at_failed_batch() {
        let c = BatchCaller { calls: Default::default(), fail_batch: Some(1) };
        let mut rows = reaction_rows(45);
        let (req, fails) = enrich_reactions(&c, &mut rows).await;
        assert_eq!(req, 2, "失败批次之后不再计数");
        assert_eq!(fails.len(), 1);
        assert_eq!(fails[0]["messageIds"].as_array().unwrap().len(), 20);
        // 第 1 批已回填，第 2、3 批没有
        assert!(rows[0].get("emotionReplyList").is_some());
        assert!(rows[2 * 20].get("emotionReplyList").is_none());
        assert!(rows[2 * 44].get("emotionReplyList").is_none());
    }

    #[test]
    fn readers_and_projection() {
        let m = json!({
            "openMsgId": "m1", "openConversationId": "cid1", "senderNick": "张三",
            "sender": { "openDingTalkId": "D1" },
            "content": "{\"items\":[{\"type\":\"text\",\"data\":{\"text\":\"你好\"}},{\"type\":\"link\",\"data\":{\"text\":\"文档\",\"url\":\"https://x\"}}]}",
            "createTime": "2026-01-01 10:00:00",
            "emotionReplyList": [{ "emotionName": "赞", "replyUsers": ["u1", "u2"] }],
            "quotedMessage": { "openMessageId": "q1", "content": "原文 mediaId: @lAD123" }
        });
        let p = project_message(&m, true);
        assert_eq!(p["messageId"], "m1");
        assert_eq!(p["senderId"], "D1");
        assert_eq!(p["sender"], "张三");
        assert_eq!(p["text"], "你好文档（https://x）");
        assert_eq!(p["reactions"]["counts"][0]["count"], 2);
        assert_eq!(
            p["quotedMessage"]["resourceRefs"][0]["resourceId"],
            "@lAD123"
        );
        assert!(project_message(&m, false).get("reactions").is_none());
    }

    #[test]
    fn resource_scan() {
        let m = json!({
            "openMessageId": "m1", "openConversationId": "c1",
            "content": "{\"fileName\":\"a.pdf\",\"fileId\":\"F1\"}",
            "pic": { "mediaId": "@M2" },
            "forwardMessages": [{ "openMessageId": "m2", "content": "[文件] b.txt fileId: F9" }]
        });
        let r = resources(&m);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["type"], "mediaId");
        assert_eq!(r[0]["download"]["ready"], true);
        assert_eq!(r[1]["name"], "a.pdf");
        let deep = resources_deep(&m);
        assert_eq!(deep.len(), 3);
        assert_eq!(deep[2]["resourceId"], "F9");
        assert_eq!(deep[2]["name"], "b.txt");
    }

    #[test]
    fn pages_and_times() {
        let p = pagination(&json!({ "result": { "hasMore": true, "nextCursor": "0" } }));
        assert_eq!(p.has_more, Some(true));
        assert_eq!(p.next_cursor, None);
        assert_eq!(
            cursor_ms(&Some(json!("1700000000000"))),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            parse_time_ms(&json!(1_700_000_000)),
            Some(1_700_000_000_000)
        );
        assert_eq!(parse_time_ms(&json!("1970-01-01 08:00:01")), Some(1000));
        let s = search_items(&json!({ "result": { "conversationMessagesList": [
            { "openConversationId": "c1", "title": "群", "singleChat": false, "messages": [{ "openMessageId": "m" }] }
        ]}}));
        assert_eq!(s[0]["openConversationId"], "c1");
        assert_eq!(s[0]["conversationTitle"], "群");
        assert!(is_encrypted(&format!("{}||1||2||3", "A".repeat(40))));
        assert!(strict_collection(&json!({ "x": 1 }), &["messages"]).is_err());
        assert_eq!(
            strict_collection(&json!({ "result": { "messages": [] } }), &["messages"])
                .unwrap()
                .len(),
            0
        );
    }
}
