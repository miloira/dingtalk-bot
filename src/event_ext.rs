//! 事件补全：dws `event consume` / `+listen-meeting-invited` / `+listen-yida` / `schema` / `send`。
//!
//! 移植自 dws `internal/app/{event_command,event_listen_meeting_invited,event_listen_yida,
//! event_personal_command,event_send,event_app_push}.go` 与 `internal/event/personal/{registry,
//! output,output_meeting,calendar}.go`。
//!
//! `consume` 和 `listen` 共用同一条 Stream 长连接；收到的事件以 [`crate::BotEvent::Consumed`]
//! 发出，**不进处理链**（不会触发 hear / fallback 自动回复）。

use crate::util::MutexExt;
use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, Client, DingTalkBot, ListenerHandle};
use crate::dingtalk::event::{self, ListenPlan, RuleOptions};
use crate::dingtalk::registry::DEFINITIONS;
use crate::dingtalk::resolver::{self, Need};
use crate::dingtalk::{DtError, DtResult};
use crate::guards::StrList;

/// `consume` 参数（dws `event consume [event_key...]`）。
#[derive(Debug, Clone)]
pub struct ConsumeSpec {
    /// 一个或多个 EventKey（见 [`crate::Client::list_events`]）；不在内置目录里的按应用事件订阅
    pub event_keys: Vec<String>,
    /// 规则参数：user_id / open_dingtalk_id / group_id / role_types / calendar_ids / change_types /
    /// resource_type / resource_id，按事件类型使用（与 dws 的同名参数一致）
    pub rule: RuleOptions,
    /// 按姓名唯一解析成 userId 后填到 `rule.user_id`（单聊 / 发送人类事件）
    pub user_query: Option<String>,
    /// 按群名唯一解析成 openConversationId 后填到 `rule.group_id`（群类事件）
    pub chat_query: Option<String>,
    /// 关键词过滤（逗号分隔），只用于消息接收事件，服务端过滤
    pub query: Option<String>,
    /// 自定义服务端过滤 JSON（dws `--filter-json`），只用于消息接收事件
    pub filter_json: Option<Value>,
    /// true（默认）= 扁平记录；false = 传输信封（dws CLI 的默认输出）
    pub flatten: bool,
    /// 保留 VoIP 通话邀请里的 sdkToken（默认删除）
    pub include_voip_sdk_token: bool,
    /// 监听标签，出现在 [`crate::ConsumedEvent::label`] 和监听状态里，默认 `consume`
    pub label: Option<String>,
}

impl ConsumeSpec {
    pub fn new(event_keys: impl StrList) -> Self {
        ConsumeSpec {
            event_keys: event_keys.into_vec(),
            rule: RuleOptions::default(),
            user_query: None,
            chat_query: None,
            query: None,
            filter_json: None,
            flatten: true,
            include_voip_sdk_token: false,
            label: None,
        }
    }
}

/// `send_app_event` 参数（dws `event send`，用企业自建应用身份上报三方事件）。
#[derive(Debug, Clone, Default)]
pub struct AppEventSend {
    /// 企业自建应用 AppKey（ClientId）；省略时读环境变量 `DWS_CLIENT_ID`
    pub app_key: Option<String>,
    /// AppSecret（ClientSecret）；省略时读环境变量 `DWS_CLIENT_SECRET`
    pub app_secret: Option<String>,
    /// 应用下已发布的三方事件键，最长 128
    pub event_key: String,
    /// 本次事件 ID，最长 64；重发沿用原 ID 和原内容，新事件用新 ID
    pub event_id: String,
    /// payload 对应的已发布业务 Schema 版本
    pub payload_schema_version: String,
    /// 接收人企业内 userId，去重后 1-100 个
    pub user_ids: Vec<String>,
    /// 业务 JSON 对象，序列化后最大 32KB
    pub payload: Value,
    /// 可选：事件发生时间，带时区的 ISO 8601
    pub occurred_at: Option<String>,
}

const PUSH_URL: &str = "https://api.dingtalk.com/v1.0/event/user/push";
const TOKEN_URL: &str = "https://api.dingtalk.com/v1.0/oauth2/accessToken";

fn is_message_receive(key: &str) -> bool {
    matches!(
        key,
        "user_im_message_receive_at"
            | "user_im_message_receive_o2o"
            | "user_im_message_receive_group"
            | "user_im_message_receive_user"
            | "user_im_message_receive_o2o_all"
            | "user_im_message_receive_group_all"
    )
}

/// 扁平模式下各类事件会输出哪些顶层字段（`get_event_schema` 用）。
fn flatten_fields(key: &str) -> Value {
    let base = ["type", "event_id", "timestamp", "subscribe_id"];
    let extra: &[&str] = if key.starts_with("user_im_message_receive_") {
        &["message_id", "conversation_id", "sender", "sender_open_dingtalk_id", "content", "create_time", "event_time", "quoted_message", "forward_messages"]
    } else if key.starts_with("user_im_message_read_") {
        &["message_id", "conversation_id", "reader", "reader_open_dingtalk_id", "sender", "sender_open_dingtalk_id", "read_time", "event_time"]
    } else if key.starts_with("user_im_message_recall_") {
        &["message_id", "conversation_id", "recaller", "recaller_open_dingtalk_id", "sender", "sender_open_dingtalk_id", "recall_time", "event_time"]
    } else if key.starts_with("user_im_message_reaction_") {
        &["message_id", "conversation_id", "operator", "operator_open_dingtalk_id", "reaction_name", "reaction_text", "operation_type", "operation_time", "sender", "sender_open_dingtalk_id", "event_time"]
    } else if key == "user_meeting_invited" {
        &["biz_id", "event_time", "corp_id", "status", "title", "room_code", "scheduled_start_time", "scheduled_end_time", "room_id", "invite_time", "inviter_nick_name", "sdk_app_id", "sdk_app_uid", "sdk_expire_time", "sdk_token", "projection_error"]
    } else if key == "user_meeting_started" {
        &["biz_id", "event_time", "corp_id", "status", "title", "room_code", "scheduled_start_time", "scheduled_end_time", "started_time", "projection_error"]
    } else if key == "user_meeting_member_joined" {
        &["biz_id", "event_time", "corp_id", "status", "title", "room_code", "scheduled_start_time", "scheduled_end_time", "member.join_time", "member.nick_name", "projection_error"]
    } else if key == "user_meeting_ended" {
        &["biz_id", "event_time", "corp_id", "status", "title", "room_code", "scheduled_start_time", "scheduled_end_time", "created_time", "end_time", "projection_error"]
    } else if key == "user_calendar_event_changed" {
        &["biz_id", "event_time", "change_type", "calendar_id", "calendar_event_id", "operator_uid"]
    } else {
        &["payload"]
    };
    json!(base.iter().chain(extra.iter()).collect::<Vec<_>>())
}

impl DingTalkBot {
    /// `ConsumeSpec` → 订阅计划（dws `BuildRuleParam` + `BuildFilter`）。
    pub(crate) async fn consume_plan(&self, kind: &str, spec: &ConsumeSpec) -> DtResult<ListenPlan> {
        let mut keys: Vec<String> = Vec::new();
        for k in &spec.event_keys {
            let k = k.trim().to_string();
            if !k.is_empty() && !keys.contains(&k) {
                keys.push(k);
            }
        }
        if keys.is_empty() {
            return Err(DtError::validation("至少需要一个 event_key"));
        }
        let mut rule = spec.rule.clone();
        if let Some(q) = spec.user_query.as_deref().filter(|q| !q.trim().is_empty()) {
            if rule.user_id.is_some() || rule.open_dingtalk_id.is_some() {
                return Err(DtError::validation("user_query 不能和 user_id / open_dingtalk_id 同时指定"));
            }
            let u = resolver::resolve_user(self.caller(), q, Need::Any).await?;
            if u.user_id.is_empty() {
                rule.open_dingtalk_id = Some(u.open_dingtalk_id);
            } else {
                rule.user_id = Some(u.user_id);
            }
        }
        if let Some(q) = spec.chat_query.as_deref().filter(|q| !q.trim().is_empty()) {
            if rule.group_id.is_some() {
                return Err(DtError::validation("chat_query 不能和 group_id 同时指定"));
            }
            rule.group_id = Some(resolver::resolve_chat(self.caller(), q).await?.open_conversation_id);
        }
        let filter = event::build_filter(spec.filter_json.as_ref(), spec.query.as_deref());
        if filter.is_some() {
            if let Some(k) = keys.iter().find(|k| !is_message_receive(k)) {
                return Err(DtError::validation(format!("query / filter_json 只用于消息接收事件，{k} 不支持")));
            }
        }
        let items = keys.iter().map(|k| event::build_rule_param(k, &rule)).collect::<DtResult<Vec<_>>>()?;
        Ok(ListenPlan {
            kind: kind.to_string(),
            items,
            filter,
            flatten: spec.flatten,
            include_voip_sdk_token: spec.include_voip_sdk_token,
        })
    }

    /// 监听发给自己的会议邀请（dws `event +listen-meeting-invited`）：订阅 `user_meeting_invited`，扁平输出
    /// `room_id`、`invite_time` 和 MeetingSDK 入会凭证。
    ///
    /// 记录里的 `sdk_token` 是**敏感的入会凭证**，只交给入会流程使用，不要写日志或转发。
    pub fn listen_meeting_invited(&self) -> ListenerHandle {
        let mut s = ConsumeSpec::new(["user_meeting_invited"]);
        s.label = Some("meeting-invited".into());
        self.consume(s)
    }

    /// 一次订阅全部宜搭审批与表单个人事件（dws `event +listen-yida`，目前 10 类）。
    pub fn listen_yida(&self) -> ListenerHandle {
        let keys: Vec<&str> = DEFINITIONS
            .iter()
            .filter(|d| d.category == "yida" && d.status == "enabled" && d.public)
            .map(|d| d.key)
            .collect();
        let mut s = ConsumeSpec::new(keys);
        s.label = Some("yida".into());
        self.consume(s)
    }
}

impl Client {
    /// 事件的字段说明（dws `event schema <event_key>`）。只读。
    ///
    /// 内置事件返回目录定义 + 扁平模式下输出的顶层字段（`flattenFields`）；不在目录里的应用事件
    /// 查询服务端已发布的业务 Schema（需要登录），`payload_schema_version` 只对应用事件有效。
    pub async fn get_event_schema(&self, event_key: &str, payload_schema_version: Option<&str>) -> ApiResult {
        let key = event_key.trim();
        if key.is_empty() {
            return ApiResult::invalid("event_key 不能为空");
        }
        if let Some(d) = DEFINITIONS.iter().find(|d| d.key == key) {
            if payload_schema_version.is_some_and(|v| !v.trim().is_empty()) {
                return ApiResult::invalid("payload_schema_version 只用于应用事件");
            }
            if !d.public {
                return ApiResult::invalid(&format!("{key} 不是公开事件"));
            }
            return ApiResult {
                ok: true,
                data: Some(json!({
                    "eventKey": d.key, "displayName": d.name, "description": d.desc, "category": d.category,
                    "ruleType": d.rule, "status": d.status, "requiredParams": d.required,
                    "flattenFields": flatten_fields(d.key),
                    "transportFields": ["type", "event_id", "event_born_time", "event_type", "subscribe_id", "rule_type", "data", "received_at_unix_ms"],
                })),
                tool: Some("event/schema".into()),
                ..Default::default()
            };
        }
        let r = async {
            if self.dingtalk().is_none() {
                return Err(DtError::validation("应用事件 schema 需要登录态"));
            }
            let client = self.event_client().await?;
            let v = client.get_schema(key, payload_schema_version).await?;
            let s = |a: &str, b: &str| {
                v.get(a).or_else(|| v.get(b)).map(crate::dingtalk::chatmsg::scalar_string).unwrap_or_default()
            };
            Ok::<_, DtError>(json!({
                "eventKey": s("eventKey", "event_key"),
                "displayName": s("displayName", "display_name"),
                "description": s("description", "description"),
                "category": s("category", "category"),
                "producerUnifiedAppId": s("producerUnifiedAppId", "producer_unified_app_id"),
                "payloadSchemaVersion": s("payloadSchemaVersion", "payload_schema_version"),
                "scope": s("scope", "scope"),
                "jqRootPath": ".payload",
                "schema": v.get("payloadSchema").or_else(|| v.get("payload_schema")).cloned().unwrap_or(Value::Null),
            }))
        }
        .await;
        match r {
            Ok(d) => ApiResult { ok: true, data: Some(d), tool: Some("event/schema".into()), ..Default::default() },
            Err(e) => ApiResult { tool: Some("event/schema".into()), ..ApiResult::err(&e) },
        }
    }

    /// 用企业自建应用身份上报三方事件（dws `event send` → `POST /v1.0/event/user/push`）。写操作，受 dry_run 控制。
    ///
    /// 不需要用户登录，只用应用凭证。`status` 为 `ACCEPTED` 表示本次接纳，`DUPLICATE` 表示同一 event_id
    /// 此前已接纳；接纳不代表对方已经收到。
    pub async fn send_app_event(&self, req: AppEventSend) -> ApiResult {
        const TOOL: &str = "event/send";
        let body = match validate_send(&req) {
            Ok(b) => b,
            Err(e) => {
                self.log(json!({ "dir": "fail", "action": "eventSend", "error": e.to_string() }));
                return ApiResult { tool: Some(TOOL.into()), ..ApiResult::err(&e) };
            }
        };
        if self.options().dry_run {
            self.log(json!({ "dir": "out", "dryRun": true, "action": "eventSend", "tool": TOOL, "to": { "userIds": body["userIds"] } }));
            return ApiResult { ok: true, dry_run: true, tool: Some(TOOL.into()), arguments: Some(body), ..Default::default() };
        }
        let r = push_app_event(&req, &body, self.options().timeout).await;
        let ok = r.is_ok();
        self.log(json!({ "dir": if ok { "out" } else { "fail" }, "action": "eventSend", "to": { "userIds": body["userIds"] },
            "error": r.as_ref().err().map(|e| e.to_string()) }));
        match r {
            Ok(d) => ApiResult { ok: true, data: Some(d), tool: Some(TOOL.into()), arguments: Some(body), ..Default::default() },
            Err(e) => ApiResult { tool: Some(TOOL.into()), arguments: Some(body), ..ApiResult::err(&e) },
        }
    }
}

/// dws `validateEventSend`：返回请求体。
fn validate_send(r: &AppEventSend) -> DtResult<Value> {
    for (name, v, max) in [
        ("event_key", &r.event_key, 128),
        ("event_id", &r.event_id, 64),
        ("payload_schema_version", &r.payload_schema_version, 64),
    ] {
        let t = v.trim();
        if t.is_empty() {
            return Err(DtError::validation(format!("{name} 不能为空")));
        }
        if t.chars().count() > max {
            return Err(DtError::validation(format!("{name} 最长 {max} 字符")));
        }
    }
    let mut users: Vec<String> = Vec::new();
    for u in &r.user_ids {
        let u = u.trim().to_string();
        if !u.is_empty() && !users.contains(&u) {
            users.push(u);
        }
    }
    if users.is_empty() || users.len() > 100 {
        return Err(DtError::validation("user_ids 去重后需要 1-100 个企业内 userId"));
    }
    if users.iter().any(|u| u.chars().count() > 64) {
        return Err(DtError::validation("user_ids 单个值最长 64 字符"));
    }
    if !r.payload.is_object() {
        return Err(DtError::validation("payload 必须是 JSON 对象"));
    }
    if r.payload.to_string().len() > 32 * 1024 {
        return Err(DtError::validation("payload 超过 32KB"));
    }
    let mut m = Map::new();
    m.insert("eventKey".into(), json!(r.event_key.trim()));
    m.insert("eventId".into(), json!(r.event_id.trim()));
    m.insert("payloadSchemaVersion".into(), json!(r.payload_schema_version.trim()));
    m.insert("userIds".into(), json!(users));
    m.insert("payload".into(), r.payload.clone());
    if let Some(t) = r.occurred_at.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let ok = chrono::DateTime::parse_from_rfc3339(t).is_ok_and(|d| d.timestamp_millis() > 0);
        if !ok {
            return Err(DtError::validation("occurred_at 需要带时区的 ISO 8601 时间，且晚于 1970-01-01"));
        }
        m.insert("occurredAt".into(), json!(t));
    }
    Ok(Value::Object(m))
}

fn env_or(v: &Option<String>, key: &str) -> Option<String> {
    v.clone()
        .or_else(|| std::env::var(key).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 应用访问令牌（有效期约 2 小时）：按 (appKey, appSecret 哈希) 缓存，提前 5 分钟刷新，
/// 批量上报事件时不必每次都先换一次令牌。
async fn app_access_token(
    http: &reqwest::Client,
    key: &str,
    secret: &str,
    timeout: std::time::Duration,
) -> DtResult<String> {
    use std::time::{Duration, Instant};
    let cache_key = app_token_key(key, secret);
    if let Some((t, exp)) = APP_TOKENS.lock_ok().get(&cache_key) {
        if Instant::now() < *exp {
            return Ok(t.clone());
        }
    }
    let resp = http
        .post(TOKEN_URL)
        .timeout(timeout)
        .json(&json!({ "appKey": key, "appSecret": secret }))
        .send()
        .await
        .map_err(|e| DtError::network(format!("获取应用访问令牌失败: {}", e.without_url())))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let t: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let token = t.get("accessToken").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    if token.is_empty() {
        let msg = t
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("没有返回 accessToken（HTTP {status}）"));
        return Err(DtError::auth(format!("获取应用访问令牌失败：{msg}；请检查应用凭证")).with_status(status));
    }
    let ttl = t.get("expireIn").and_then(Value::as_u64).unwrap_or(7200);
    let exp = Instant::now() + Duration::from_secs(ttl.saturating_sub(300));
    APP_TOKENS.lock_ok().insert(cache_key, (token.clone(), exp));
    Ok(token)
}

type AppTokenCache = std::sync::Mutex<std::collections::HashMap<String, (String, std::time::Instant)>>;
static APP_TOKENS: std::sync::LazyLock<AppTokenCache> = std::sync::LazyLock::new(Default::default);

fn app_token_key(key: &str, secret: &str) -> String {
    format!("{key}\0{}", crate::util::sha1_hex(secret))
}

async fn push_app_event(r: &AppEventSend, body: &Value, timeout: std::time::Duration) -> DtResult<Value> {
    let (Some(key), Some(secret)) = (env_or(&r.app_key, "DWS_CLIENT_ID"), env_or(&r.app_secret, "DWS_CLIENT_SECRET")) else {
        return Err(DtError::validation("缺少应用凭证：传 app_key / app_secret，或设置环境变量 DWS_CLIENT_ID / DWS_CLIENT_SECRET"));
    };
    let http = crate::dingtalk::files::transfer_http()?;
    let token = app_access_token(http, &key, &secret, timeout).await?;
    let resp = http
        .post(PUSH_URL)
        .timeout(timeout)
        .header("x-acs-dingtalk-access-token", &token)
        .json(body)
        .send()
        .await
        .map_err(|e| DtError::network(format!("事件上报请求失败，接纳结果未确认；重发时沿用原 event_id: {e}")))?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 {
        // 令牌可能已被吊销：丢掉缓存，下次重新获取
        APP_TOKENS.lock_ok().remove(&app_token_key(&key, &secret));
    }
    let text = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let code = ["code", "errorCode", "errcode"]
        .iter()
        .filter_map(|k| v.get(*k))
        .map(crate::dingtalk::chatmsg::scalar_string)
        .find(|c| !c.is_empty() && c != "0");
    if status != 200 || code.is_some() || v.get("success") == Some(&Value::Bool(false)) {
        let detail = ["message", "errorMsg", "errmsg"]
            .iter()
            .find_map(|k| v.get(*k).and_then(Value::as_str))
            .unwrap_or_default()
            .replace(&token, "[REDACTED]");
        let mut e = DtError::api(format!("事件上报失败 (HTTP {status}){}", if detail.is_empty() { String::new() } else { format!(": {detail}") }));
        e.code = code;
        return Err(e);
    }
    let rec = v.get("result").filter(|x| x.is_object()).unwrap_or(&v);
    let eid = rec.get("eventId").and_then(Value::as_str).unwrap_or_default();
    let st = rec.get("status").and_then(Value::as_str).unwrap_or_default();
    if eid != body["eventId"].as_str().unwrap_or_default() || !["ACCEPTED", "DUPLICATE"].contains(&st) {
        return Err(DtError::api("事件上报没有返回有效回执；重发时沿用原 event_id 和原内容"));
    }
    Ok(json!({ "eventId": eid, "status": st, "duplicate": st == "DUPLICATE" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_validation() {
        let mut r = AppEventSend {
            event_key: "app_x".into(),
            event_id: "e1".into(),
            payload_schema_version: "3".into(),
            user_ids: vec!["u1".into(), " u1 ".into(), "u2".into()],
            payload: json!({ "a": 1 }),
            ..Default::default()
        };
        let b = validate_send(&r).unwrap();
        assert_eq!(b["userIds"], json!(["u1", "u2"]));
        assert!(b.get("occurredAt").is_none());
        r.occurred_at = Some("2026-01-02T03:04:05+08:00".into());
        assert_eq!(validate_send(&r).unwrap()["occurredAt"], "2026-01-02T03:04:05+08:00");
        r.occurred_at = Some("2026-01-02 03:04:05".into());
        assert!(validate_send(&r).is_err());
        r.occurred_at = None;
        r.payload = json!([1]);
        assert!(validate_send(&r).is_err());
        r.payload = json!({});
        r.user_ids = vec![];
        assert!(validate_send(&r).is_err());
    }
}
