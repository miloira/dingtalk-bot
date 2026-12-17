//! 个人事件：订阅控制面、Stream 长连接、事件投影。
//!
//! 移植自 dws `event +listen-im` 的整条链路（`internal/app/event_listen_im.go`、
//! `event_personal_command.go`、`internal/event/personal`、`internal/event/source/personal.go`、
//! `internal/event/dedup`），但在进程内完成：不起 `_bus` 守护进程、没有 IPC。
//!
//! 流程：`POST {MCP}/dws/subscription/user` 按 EventKey 建订阅 → `POST {MCP}/stream/connections/ticket`
//! 取票 → WebSocket 收帧并 ACK → 去重 → 按 (subscribe_id, event_type) 路由 → 投影成与
//! `dws ... -f ndjson` 相同的扁平 JSON → 退出时逆序取消订阅。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::auth::Session;
use super::config;
use super::error::{DtError, DtResult, ErrorKind};
use super::registry;

/* ------------------------------------------------------------------ */
/* EventKey                                                            */
/* ------------------------------------------------------------------ */

pub const EVENT_MENTION: &str = "user_im_message_receive_at";
pub const EVENT_ALL_SINGLE_CHAT: &str = "user_im_message_receive_o2o_all";
pub const EVENT_ALL_GROUP_CHAT: &str = "user_im_message_receive_group_all";
pub const EVENT_FROM_USER: &str = "user_im_message_receive_user";
pub const EVENT_IN_CHAT: &str = "user_im_message_receive_group";
pub const EVENT_REACTION_O2O: &str = "user_im_message_reaction_o2o";
pub const EVENT_REACTION_GROUP: &str = "user_im_message_reaction_group";
pub const EVENT_READ_O2O: &str = "user_im_message_read_o2o";
pub const EVENT_READ_GROUP: &str = "user_im_message_read_group";
pub const EVENT_RECALL_O2O: &str = "user_im_message_recall_o2o";
pub const EVENT_RECALL_GROUP: &str = "user_im_message_recall_group";

const DEFAULT_SOURCE_ID: &str = "open";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// 这么久没收到任何帧就重连（dws 没有，属于加固）。
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// 客户端 WS ping 间隔，用来尽早发现半开连接。
const CLIENT_PING: Duration = Duration::from_secs(60);
const DEDUP_CAPACITY: usize = 8192;
/// 订阅刚建立、路由还没写入时到达的事件最多缓存这么多条、这么久。
const PENDING_CAP: usize = 64;
const PENDING_TTL: Duration = Duration::from_secs(5);
const CLI_VERSION: &str = "unknown";

/// 已解析的监听目标（姓名 / 群名需要先用 resolver 解析成 ID）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListenTarget {
    /// kind=sender：userId（staffId）
    pub user_id: Option<String>,
    /// kind=sender：openDingTalkId
    pub open_dingtalk_id: Option<String>,
    /// kind=group：openConversationId
    pub chat_id: Option<String>,
}

/// 一个 EventKey 的订阅计划。
#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub event_key: String,
    pub rule_type: String,
    /// 订阅规则参数（键有序，与 dws JSON 序列化一致）。`None` = filterRule 留空（应用事件要求如此）。
    pub rule_param: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListenPlan {
    pub kind: String,
    pub items: Vec<PlanItem>,
    /// `--query` 关键词过滤，服务端执行。
    pub filter: Option<Value>,
    /// true = 扁平记录（dws `--flatten`）；false = 传输信封（dws 默认输出）。
    pub flatten: bool,
    /// 是否保留 VoIP 事件里的 sdkToken（默认删除）。
    pub include_voip_sdk_token: bool,
}

/// `event consume` 的规则参数（dws `personal.RuleOptions`）。
#[derive(Debug, Clone, Default)]
pub struct RuleOptions {
    /// 期望的 ruleType（校验用，可省略）
    pub rule_type: Option<String>,
    pub user_id: Option<String>,
    pub open_dingtalk_id: Option<String>,
    pub group_id: Option<String>,
    /// 待办事件：creator / executor / participant，省略 = 全部
    pub role_types: Vec<String>,
    /// 日程事件：`None` = 不限；`Some(vec![])` = 不匹配任何日历
    pub calendar_ids: Option<Vec<String>>,
    /// 日程事件：eventCreated / eventUpdated / eventCancelled / `*`
    pub change_types: Option<Vec<String>>,
    /// 文档事件：my_file / my_wiki / team_file / team_wiki / node / group
    pub resource_type: Option<String>,
    pub resource_id: Option<String>,
}

fn opt_trim(o: &Option<String>) -> String {
    o.as_deref().unwrap_or_default().trim().to_string()
}

/// 每个 EventKey 的 ruleType + 规则参数（dws `personal.BuildRuleParam`）。不在内置目录里的按应用事件处理。
pub fn build_rule_param(event_key: &str, o: &RuleOptions) -> DtResult<PlanItem> {
    let key = event_key.trim();
    if key.is_empty() {
        return Err(DtError::validation("event_key 不能为空"));
    }
    let user = opt_trim(&o.user_id);
    let open = opt_trim(&o.open_dingtalk_id);
    let group = opt_trim(&o.group_id);
    let want_rule = opt_trim(&o.rule_type);
    let item = |rule: &str, p: Option<BTreeMap<String, Value>>| PlanItem {
        event_key: key.to_string(),
        rule_type: rule.to_string(),
        rule_param: p,
    };
    let no_target = |what: &str| -> DtResult<()> {
        if !user.is_empty() {
            return Err(DtError::validation(format!("{key} 不支持 user_id{what}")));
        }
        if !open.is_empty() {
            return Err(DtError::validation(format!("{key} 不支持 open_dingtalk_id{what}")));
        }
        if !group.is_empty() {
            return Err(DtError::validation(format!("{key} 不支持 group_id{what}")));
        }
        Ok(())
    };
    let Some(def) = registry::DEFINITIONS.iter().find(|d| d.key == key) else {
        // 应用事件：服务端固定 ruleType=all 且 filterRule 为空，不接受任何目标参数
        if !want_rule.is_empty() && want_rule != "all" {
            return Err(DtError::validation(format!("rule_type {want_rule:?} 与应用事件的 ruleType \"all\" 不一致")));
        }
        no_target("（应用事件）")?;
        if !o.role_types.is_empty() {
            return Err(DtError::validation(format!("应用事件 {key} 不支持 role_types")));
        }
        return Ok(item("all", None));
    };
    if !want_rule.is_empty() && want_rule != def.rule {
        return Err(DtError::validation(format!("rule_type {want_rule:?} 与 {key} 的 ruleType {:?} 不一致", def.rule)));
    }
    if def.status == "pending" {
        return Err(DtError::validation(format!("{key} 的 schema 尚未发布，暂不能订阅")));
    }
    if !def.public {
        return Err(DtError::validation(format!("{key} 不是公开事件")));
    }
    if key == "user_calendar_event_changed" {
        no_target("")?;
        if !o.role_types.is_empty() {
            return Err(DtError::validation(format!("{key} 不支持 role_types")));
        }
        let mut p = BTreeMap::new();
        for (flag, k, vals) in [
            ("calendar_ids", "calendarIds", &o.calendar_ids),
            ("change_types", "changeTypes", &o.change_types),
        ] {
            let Some(vals) = vals else { continue };
            let mut out: Vec<String> = Vec::new();
            for v in vals {
                let v = v.trim();
                if v.is_empty() {
                    return Err(DtError::validation(format!("{flag} 不能包含空值")));
                }
                if k == "changeTypes" && !["*", "eventCreated", "eventUpdated", "eventCancelled"].contains(&v) {
                    return Err(DtError::validation("change_types 只支持 eventCreated、eventUpdated、eventCancelled 或 *"));
                }
                if !out.iter().any(|x| x == v) {
                    out.push(v.to_string());
                }
            }
            if out.iter().any(|x| x == "*") && out.len() > 1 {
                return Err(DtError::validation(format!("{flag} 不能把 * 和具体值混用")));
            }
            out.sort();
            p.insert(k.to_string(), json!(out));
        }
        return Ok(item("all", Some(p)));
    }
    if o.calendar_ids.is_some() || o.change_types.is_some() {
        return Err(DtError::validation("calendar_ids / change_types 只用于 user_calendar_event_changed"));
    }
    if def.category == "todo" {
        no_target("，请用 role_types")?;
        let mut roles: Vec<&str> = Vec::new();
        for r in o.role_types.iter().flat_map(|s| s.split(',')).map(str::trim).filter(|s| !s.is_empty()) {
            if !["creator", "executor", "participant"].contains(&r) {
                return Err(DtError::validation(format!("role_types 含不支持的角色 {r:?}；可选 creator、executor、participant")));
            }
            if roles.contains(&r) {
                return Err(DtError::validation(format!("role_types 里 {r:?} 重复")));
            }
            roles.push(r);
        }
        let ordered: Vec<&str> = ["creator", "executor", "participant"]
            .into_iter()
            .filter(|r| roles.is_empty() || roles.contains(r))
            .collect();
        return Ok(item(def.rule, Some(BTreeMap::from([("roleTypes".to_string(), json!(ordered))]))));
    }
    if !o.role_types.is_empty() {
        return Err(DtError::validation(format!("{key} 不支持 role_types")));
    }
    match def.rule {
        "at" | "all" => {
            no_target("")?;
            Ok(item(def.rule, Some(BTreeMap::new())))
        }
        "singleChat" | "sender" => {
            if !group.is_empty() {
                return Err(DtError::validation(format!("{key} 不支持 group_id，请用 user_id 或 open_dingtalk_id")));
            }
            let p = match (user.is_empty(), open.is_empty()) {
                (false, false) => return Err(DtError::validation(format!("{key} 的 user_id 和 open_dingtalk_id 只能二选一"))),
                (true, true) => return Err(DtError::validation(format!("{key} 必须指定 user_id 或 open_dingtalk_id"))),
                (true, false) => [("targetUid", open.clone()), ("targetUidType", "openDingtalkId".into())],
                (false, true) => [("targetUid", user.clone()), ("targetUidType", "staffId".into())],
            };
            Ok(item(def.rule, Some(p.into_iter().map(|(k, v)| (k.to_string(), json!(v))).collect())))
        }
        "group" => {
            if !user.is_empty() || !open.is_empty() {
                return Err(DtError::validation(format!("{key} 只接受 group_id")));
            }
            if group.is_empty() {
                return Err(DtError::validation(format!("{key} 必须指定 group_id")));
            }
            if group.contains(',') || group.contains('，') {
                return Err(DtError::validation("group_id 只能是一个 openConversationId，多群请分别订阅"));
            }
            Ok(item(def.rule, Some(BTreeMap::from([("openConversationId".to_string(), json!(group))]))))
        }
        "resource" => {
            no_target("，文档事件请用 resource_type / resource_id")?;
            let rt = opt_trim(&o.resource_type);
            let rid = opt_trim(&o.resource_id);
            let dentry = |v: &str| v.len() == 32 && v.chars().all(|c| c.is_ascii_alphanumeric());
            let cid = |v: &str| {
                v.len() > 3 && v.starts_with("cid") && v[3..].chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c))
            };
            match rt.as_str() {
                "" => return Err(DtError::validation(format!("{key} 必须指定 resource_type：my_file、my_wiki、team_file、team_wiki、node、group"))),
                "my_file" | "my_wiki" if !rid.is_empty() => {
                    return Err(DtError::validation(format!("个人场域 {rt} 不需要 resource_id")))
                }
                "my_file" | "my_wiki" => {}
                "team_file" | "team_wiki" | "node" if !dentry(&rid) => {
                    return Err(DtError::validation(format!("{rt} 场域的 resource_id 必须是 32 位字母数字的 dentryUuid")))
                }
                "team_file" | "team_wiki" | "node" => {}
                "group" if rid.contains(',') || rid.contains('，') || !cid(&rid) => {
                    return Err(DtError::validation("group 场域的 resource_id 必须是单个群 openConversationId"))
                }
                "group" => {}
                other => return Err(DtError::validation(format!("resource_type {other:?} 不支持；可选 my_file、my_wiki、team_file、team_wiki、node、group"))),
            }
            let mut p = BTreeMap::from([("resourceType".to_string(), json!(rt))]);
            if !rid.is_empty() {
                p.insert("resourceId".into(), json!(rid));
            }
            Ok(item(def.rule, Some(p)))
        }
        other => Err(DtError::validation(format!("{key} 的 ruleType {other:?} 暂不支持订阅"))),
    }
}

/// `filter_json` + `query` 合成服务端过滤条件（dws `personal.BuildFilter`）。
pub fn build_filter(filter_json: Option<&Value>, query: Option<&str>) -> Option<Value> {
    fn alias(v: &Value) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, x)| {
                        let x = if k == "field" {
                            match x.as_str() {
                                Some("content") => json!("payload.body.content"),
                                Some("conversation_id") => json!("payload.body.openConversationId"),
                                Some("sender") => json!("payload.body.sender"),
                                Some("sender_open_dingtalk_id") => json!("payload.body.senderOpenDingTalkId"),
                                _ => x.clone(),
                            }
                        } else {
                            alias(x)
                        };
                        (k.clone(), x)
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(alias).collect()),
            _ => v.clone(),
        }
    }
    let mut parts = Vec::new();
    if let Some(f) = filter_json.filter(|f| !f.is_null()) {
        parts.push(alias(f));
    }
    let q: Vec<&str> = query.unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    if !q.is_empty() {
        parts.push(json!({ "field": "payload.body.content", "op": "contains_any", "value": q }));
    }
    match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(json!({ "and": parts })),
    }
}

fn clean(o: &Option<String>) -> Option<String> {
    o.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// kind + events → 每个 EventKey 的订阅（dws `compileListenIMPlan` + `BuildRuleParam`）。
pub fn compile_plan(
    kind: &str,
    events: &[String],
    target: &ListenTarget,
    query: Option<&str>,
) -> DtResult<ListenPlan> {
    let kind = {
        let k = kind.trim().to_lowercase();
        if k.is_empty() {
            "at-me".to_string()
        } else {
            k
        }
    };
    let mut evs: Vec<String> = Vec::new();
    for e in events {
        let e = e.trim().to_lowercase();
        if !e.is_empty() && !evs.contains(&e) {
            evs.push(e);
        }
    }
    if evs.is_empty() {
        evs.push("message".into());
    }
    let keywords: Vec<String> = query
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if !keywords.is_empty() && evs.iter().any(|e| e != "message") {
        return Err(DtError::validation("query 只支持 message 事件"));
    }
    let user = clean(&target.user_id);
    let open = clean(&target.open_dingtalk_id);
    let chat = clean(&target.chat_id);
    let n_user = user.is_some() as u8 + open.is_some() as u8;
    let n_chat = chat.is_some() as u8;

    type RuleOf = fn(&str) -> &'static str;
    let (mapping, rule_of): (&[(&str, &str)], RuleOf) = match kind.as_str() {
        "at-me" => (&[("message", EVENT_MENTION)], |_| "at"),
        "all-direct" => (&[("message", EVENT_ALL_SINGLE_CHAT)], |_| "all"),
        "all-group" => (&[("message", EVENT_ALL_GROUP_CHAT)], |_| "all"),
        "sender" => (
            &[
                ("message", EVENT_FROM_USER),
                ("reaction", EVENT_REACTION_O2O),
                ("read", EVENT_READ_O2O),
                ("recall", EVENT_RECALL_O2O),
            ],
            |e| {
                if e == "message" {
                    "sender"
                } else {
                    "singleChat"
                }
            },
        ),
        "group" => (
            &[
                ("message", EVENT_IN_CHAT),
                ("reaction", EVENT_REACTION_GROUP),
                ("read", EVENT_READ_GROUP),
                ("recall", EVENT_RECALL_GROUP),
            ],
            |_| "group",
        ),
        _ => {
            return Err(DtError::validation(
                "kind 必须是 at-me、sender、group、all-direct 或 all-group",
            ))
        }
    };
    match kind.as_str() {
        "at-me" | "all-direct" | "all-group" if n_user + n_chat != 0 => {
            return Err(DtError::validation(format!(
                "kind {kind} 不接受用户或群目标"
            )))
        }
        "sender" if n_user != 1 || n_chat != 0 => {
            return Err(DtError::validation(
                "kind sender 必须且只能指定 user_id、open_dingtalk_id 或 user_query 之一",
            ))
        }
        "group" if n_chat != 1 || n_user != 0 => {
            return Err(DtError::validation(
                "kind group 必须且只能指定 chat_id 或 chat_query 之一",
            ))
        }
        _ => {}
    }
    if let Some(c) = &chat {
        if c.contains(',') || c.contains('，') {
            return Err(DtError::validation("chat_id 只能是一个 openConversationId"));
        }
    }
    let mut items = Vec::new();
    for e in &evs {
        let key = mapping
            .iter()
            .find(|(n, _)| n == e)
            .map(|(_, k)| *k)
            .ok_or_else(|| DtError::validation(format!("kind {kind} 不支持 event {e}")))?;
        let rule_type = rule_of(e);
        let mut rp: BTreeMap<String, Value> = BTreeMap::new();
        match rule_type {
            "sender" | "singleChat" => {
                if let Some(o) = &open {
                    rp.insert("targetUid".into(), json!(o));
                    rp.insert("targetUidType".into(), json!("openDingtalkId"));
                } else if let Some(u) = &user {
                    rp.insert("targetUid".into(), json!(u));
                    rp.insert("targetUidType".into(), json!("staffId"));
                }
            }
            "group" => {
                rp.insert(
                    "openConversationId".into(),
                    json!(chat.clone().unwrap_or_default()),
                );
            }
            _ => {}
        }
        if !items.iter().any(|i: &PlanItem| i.event_key == key) {
            items.push(PlanItem {
                event_key: key.to_string(),
                rule_type: rule_type.to_string(),
                rule_param: Some(rp),
            });
        }
    }
    let filter = (!keywords.is_empty()).then(
        || json!({ "field": "payload.body.content", "op": "contains_any", "value": keywords }),
    );
    Ok(ListenPlan {
        kind,
        items,
        filter,
        flatten: true,
        include_voip_sdk_token: false,
    })
}

/* ------------------------------------------------------------------ */
/* 身份                                                                */
/* ------------------------------------------------------------------ */

/// 个人事件身份（dws `personal.Identity`）。
#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub corp_id: String,
    pub user_id: String,
    pub client_id: String,
    pub source_id: String,
}

impl Identity {
    pub fn key(&self) -> String {
        if !self.corp_id.is_empty() && !self.user_id.is_empty() {
            format!(
                "corp_user\0{}\0{}\0{}\0{}",
                self.corp_id, self.user_id, self.client_id, self.source_id
            )
        } else {
            format!(
                "unknown\0{}\0{}\0{}\0{}",
                self.corp_id, self.user_id, self.client_id, self.source_id
            )
        }
    }
}

/// 订阅幂等键。在 dws 的算法里额外混入 `dingtalk-bot`，避免和本机 dws 的同名订阅撞在一起
/// （否则退出时取消订阅会把 dws 的也取消掉）。
pub fn idempotency_key(ident: &Identity, item: &PlanItem, filter: Option<&Value>) -> String {
    let rule = serde_json::to_string(&item.rule_param).unwrap();
    let filt = filter.map(canonical_json).unwrap_or_default();
    let mut h = Sha256::new();
    for (i, part) in [
        ident.key().as_str(),
        item.event_key.as_str(),
        item.rule_type.as_str(),
        rule.as_str(),
        filt.as_str(),
        "ding-bot",
    ]
    .iter()
    .enumerate()
    {
        if i > 0 {
            h.update([0u8]);
        }
        h.update(part.as_bytes());
    }
    format!("dws-cli-{}", hex::encode(&h.finalize()[..8]))
}

/// 键排序的紧凑 JSON（等价 Go `json.Marshal(map)`）。
fn canonical_json(v: &Value) -> String {
    fn sort(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let b: BTreeMap<&String, Value> = m.iter().map(|(k, v)| (k, sort(v))).collect();
                let mut out = Map::new();
                for (k, v) in b {
                    out.insert(k.clone(), v);
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(sort).collect()),
            o => o.clone(),
        }
    }
    sort(v).to_string()
}

/// `GET {MCP}/cli/clientId`（无鉴权），最多 3 次。
pub async fn fetch_client_id(http: &reqwest::Client, mcp_base: &str) -> DtResult<String> {
    let url = format!("{mcp_base}/cli/clientId");
    let mut last = DtError::network("获取 clientId 失败");
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        let resp = match http
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last = e.into();
                continue;
            }
        };
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        if status == 429 || status >= 500 {
            last = DtError::api(format!("获取 clientId: HTTP {status}")).with_status(status);
            continue;
        }
        let v: Value = serde_json::from_str(&text)
            .map_err(|_| DtError::api(format!("获取 clientId: HTTP {status}，响应不是 JSON")))?;
        if v.get("success").and_then(Value::as_bool) != Some(true) {
            return Err(DtError::api(format!(
                "获取 clientId 失败: {}",
                v.get("errorMsg")
                    .and_then(Value::as_str)
                    .unwrap_or("success=false")
            ))
            .with_code(
                v.get("errorCode")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ));
        }
        let id = v
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if id.is_empty()
            || id.len() > 1024
            || id
                .chars()
                .any(|c| c == '<' || c == '>' || c.is_whitespace() || c.is_control())
        {
            return Err(DtError::api("获取 clientId: 返回值无效"));
        }
        return Ok(id);
    }
    Err(last)
}

/* ------------------------------------------------------------------ */
/* 控制面 + 取票                                                        */
/* ------------------------------------------------------------------ */

/// 个人事件控制面客户端。
pub struct EventClient {
    session: Arc<Session>,
    http: reqwest::Client,
    ident: Identity,
    mcp_base: String,
}

impl EventClient {
    /// 由当前登录态构造（解析 corp / user / clientId / sourceId）。
    pub async fn new(session: Arc<Session>) -> DtResult<EventClient> {
        let token = session.token().await?;
        let cfg = session.config_dir().to_path_buf();
        let mcp_base = config::mcp_base(&cfg, token.is_intl());
        // 控制面请求共用一个客户端（连接池复用）；构建失败返回错误而不是 panic
        static HTTP: std::sync::LazyLock<Result<reqwest::Client, String>> =
            std::sync::LazyLock::new(|| {
                reqwest::Client::builder()
                    .timeout(CONTROL_TIMEOUT)
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|e| e.to_string())
            });
        let http = HTTP
            .as_ref()
            .map_err(|e| DtError::network(format!("HTTP 客户端不可用: {e}")))?
            .clone();
        let env_client = std::env::var("DWS_CLIENT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let client_id = match env_client {
            Some(c) => c,
            None if !token.client_id.is_empty() => token.client_id.clone(),
            None => fetch_client_id(&http, &mcp_base).await?,
        };
        let source_id = std::env::var("DWS_STREAM_SOURCE_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_SOURCE_ID.into());
        Ok(EventClient {
            session,
            http,
            ident: Identity {
                corp_id: token.corp_id.trim().to_string(),
                user_id: token.user_id.trim().to_string(),
                client_id,
                source_id,
            },
            mcp_base,
        })
    }

    pub fn identity(&self) -> &Identity {
        &self.ident
    }

    fn control_url(&self, path: &str) -> String {
        let base = std::env::var("DWS_PERSONAL_EVENT_BASE_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}/dws", self.mcp_base));
        format!("{base}{path}")
    }

    fn ticket_url(&self) -> String {
        std::env::var("DWS_STREAM_TICKET_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}/stream/connections/ticket", self.mcp_base))
    }

    async fn control(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        query: &[(&str, String)],
    ) -> DtResult<Value> {
        let token = self.session.token().await?;
        let mut req = self
            .http
            .request(method, self.control_url(path))
            .header("Authorization", format!("Bearer {}", token.access_token))
            .header("x-user-access-token", &token.access_token)
            .header("X-DWS-Client-Id", &self.ident.client_id)
            .header("X-DWS-Source-Id", &self.ident.source_id)
            .header("X-Cli-Version", CLI_VERSION)
            .header("User-Agent", format!("dws-cli/{CLI_VERSION}"))
            .header("Accept", "application/json");
        if !self.ident.corp_id.is_empty() {
            req = req.header("X-DWS-Corp-Id", &self.ident.corp_id);
        }
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(b) = body {
            req = req.header("Content-Type", "application/json").json(b);
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let text = resp.text().await?;
        decode_envelope(path, status, &text)
    }

    /// 创建一个订阅，返回 subscribe_id。
    pub async fn create_subscription(
        &self,
        item: &PlanItem,
        filter: Option<&Value>,
    ) -> DtResult<String> {
        let mut ext = Map::new();
        if let Some(f) = filter {
            ext.insert("filter".into(), f.clone());
        }
        ext.insert(
            "idempotencyKey".into(),
            json!(idempotency_key(&self.ident, item, filter)),
        );
        ext.insert("ruleType".into(), json!(item.rule_type));
        let mut body = Map::new();
        body.insert("clientId".into(), json!(self.ident.client_id));
        if !self.ident.source_id.is_empty() {
            body.insert("sourceId".into(), json!(self.ident.source_id));
        }
        body.insert("eventKey".into(), json!(item.event_key));
        // 应用事件的 filterRule 必须留空（"{}" 会触发服务端 FILTER_RULE_NOT_SUPPORTED）
        body.insert(
            "filterRule".into(),
            json!(item
                .rule_param
                .as_ref()
                .map(|p| serde_json::to_string(p).unwrap())
                .unwrap_or_default()),
        );
        body.insert("deliveryPref".into(), json!("realtime"));
        body.insert("ext".into(), Value::Object(ext));
        let r = self
            .control(
                reqwest::Method::POST,
                "/subscription/user",
                Some(&Value::Object(body)),
                &[],
            )
            .await?;
        let id = subscription_id(&r);
        if id.is_empty() {
            return Err(DtError::api(format!(
                "创建订阅 {} 没有返回 subscribe_id",
                item.event_key
            )));
        }
        Ok(id)
    }

    /// 取消订阅；NOT_FOUND 视为成功。
    pub async fn cancel_subscription(&self, sub_id: &str) -> DtResult<()> {
        match self
            .control(
                reqwest::Method::POST,
                "/subscription/cancel",
                Some(&json!({ "subId": sub_id })),
                &[],
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e)
                if matches!(
                    e.code.as_deref(),
                    Some("PERSONAL_EVENT_NOT_FOUND" | "NOT_FOUND")
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// 当前身份的全部订阅（`GET /event/sublist`，自动翻页）。
    pub async fn list_subscriptions(&self) -> DtResult<Vec<Value>> {
        let mut out = Vec::new();
        for page in 1..=10000u32 {
            let r = self
                .control(
                    reqwest::Method::GET,
                    "/event/sublist",
                    None,
                    &[
                        ("clientId", self.ident.client_id.clone()),
                        ("sourceId", self.ident.source_id.clone()),
                        ("pageSize", "100".into()),
                        ("pageNo", page.to_string()),
                    ],
                )
                .await?;
            let items = r
                .get("items")
                .or_else(|| r.get("list"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let n = items.len();
            out.extend(items.into_iter().map(normalize_subscription));
            let total = r.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
            if n == 0 || n < 100 || (total > 0 && out.len() >= total) {
                break;
            }
        }
        Ok(out)
    }

    /// 应用事件已发布的业务 Schema（`GET /event/schema`，dws `Client.GetSchema`）。
    /// `payload_schema_version` 省略时取当前生效版本。
    pub async fn get_schema(&self, event_key: &str, payload_schema_version: Option<&str>) -> DtResult<Value> {
        let mut q = vec![("eventKey", event_key.trim().to_string())];
        if let Some(v) = payload_schema_version.map(str::trim).filter(|v| !v.is_empty()) {
            q.push(("payloadSchemaVersion", v.to_string()));
        }
        self.control(reqwest::Method::GET, "/event/schema", None, &q).await
    }

    /// 自建应用事件目录（`GET /event/catalog?sourceType=appEvent`，每页 100，最多 100 页）。
    pub async fn list_catalog(
        &self,
        category: &str,
        keyword: &str,
        producer: &str,
    ) -> DtResult<Vec<Value>> {
        let mut out: Vec<Value> = Vec::new();
        for page in 1..=100u32 {
            let mut q = vec![
                ("pageNo", page.to_string()),
                ("pageSize", "100".to_string()),
                ("sourceType", "appEvent".to_string()),
            ];
            for (k, v) in [
                ("category", category),
                ("keyword", keyword),
                ("producerUnifiedAppId", producer),
            ] {
                if !v.is_empty() {
                    q.push((k, v.to_string()));
                }
            }
            let r = self
                .control(reqwest::Method::GET, "/event/catalog", None, &q)
                .await?;
            let total = r.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut events: Vec<Value> = Vec::new();
            if let Some(Value::Array(cats)) = r.get("categories") {
                for c in cats {
                    let cat = c.get("category").cloned().unwrap_or(Value::Null);
                    for e in c
                        .get("events")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                    {
                        let mut e = e;
                        if e.get("category")
                            .is_none_or(|x| x.as_str().unwrap_or_default().is_empty())
                        {
                            e["category"] = cat.clone();
                        }
                        events.push(e);
                    }
                }
            }
            if events.is_empty() {
                events = match &r {
                    Value::Array(a) => a.clone(),
                    _ => r
                        .get("items")
                        .or_else(|| r.get("list"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                };
            }
            if events.is_empty() {
                if total == 0 || out.len() >= total {
                    break;
                }
                return Err(DtError::api(format!(
                    "catalog pagination incomplete: got {}/{total} events",
                    out.len()
                )));
            }
            for e in events {
                let s = |keys: &[&str]| {
                    keys.iter()
                        .find_map(|k| e.get(*k).and_then(Value::as_str))
                        .unwrap_or_default()
                        .trim()
                        .to_string()
                };
                let key = s(&["eventKey", "event_key"]);
                if key.is_empty() || out.iter().any(|x| x["event_key"] == key) {
                    continue;
                }
                let name = s(&["name"]);
                let desc = s(&["description"]);
                out.push(json!({
                    "event_key": key, "display_name": name, "description": if desc.is_empty() { name.clone() } else { desc },
                    "category": s(&["category"]), "rule_type": "", "status": "remote",
                    "event_source": s(&["eventSource", "event_source"]),
                    "producer_unified_app_id": s(&["producerUnifiedAppId", "producer_unified_app_id"]),
                    "scope": s(&["scope"]), "required_params": null,
                }));
            }
            if total > 0 && out.len() >= total {
                break;
            }
            if r.is_array() {
                break;
            }
        }
        Ok(out)
    }

    /// 取 Stream 票据：返回 (endpoint, ticket)。401 时强制刷新一次。
    pub async fn ticket(&self) -> DtResult<(String, String)> {
        let token = self.session.token().await?;
        match self.ticket_once(&token.access_token).await {
            Err(e) if e.http_status == Some(401) => {
                let t2 = self.session.force_refresh(&token.access_token).await?;
                self.ticket_once(&t2.access_token).await
            }
            r => r,
        }
    }

    async fn ticket_once(&self, at: &str) -> DtResult<(String, String)> {
        let resp = self
            .http
            .post(self.ticket_url())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("x-user-access-token", at)
            .header("Authorization", format!("Bearer {at}"))
            .header("X-DWS-Client-Id", &self.ident.client_id)
            .header("X-DWS-Source-Id", &self.ident.source_id)
            .json(&json!({ "mode": "normal", "sourceId": self.ident.source_id }))
            .send()
            .await?;
        let status = resp.status().as_u16();
        let text = resp.text().await?;
        if !(200..300).contains(&status) {
            let kind = if status == 401 || status == 403 {
                ErrorKind::Auth
            } else {
                ErrorKind::Api
            };
            let snippet: String = text.chars().take(200).collect();
            return Err(
                DtError::new(kind, format!("取 Stream 票据: HTTP {status} {snippet}"))
                    .with_status(status),
            );
        }
        let v: Value = serde_json::from_str(&text)
            .map_err(|_| DtError::api("取 Stream 票据: 响应不是 JSON"))?;
        let t = if ["result", "data", "error"]
            .iter()
            .any(|k| v.get(*k).is_some())
        {
            match v.get("result").filter(|r| r.is_object()) {
                Some(r) => r.clone(),
                None => v.get("data").cloned().unwrap_or(Value::Null),
            }
        } else {
            v.clone()
        };
        let endpoint = t
            .get("endpoint")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let ticket = t
            .get("ticket")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if endpoint.is_empty() || ticket.is_empty() {
            let msg = v
                .get("errorMsg")
                .and_then(Value::as_str)
                .or_else(|| {
                    v.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("响应缺少 endpoint 或 ticket");
            return Err(DtError::api(format!("取 Stream 票据失败: {msg}")));
        }
        Ok((endpoint, ticket))
    }
}

/// 控制面响应信封（dws `Client.do`）。
fn decode_envelope(path: &str, status: u16, text: &str) -> DtResult<Value> {
    let parsed: Option<Value> = serde_json::from_str(text.trim()).ok();
    let err_of = |v: &Value| -> (String, String) {
        let e = v.get("error");
        let code = e
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str)
            .or_else(|| v.get("errorCode").and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        let msg = e
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .or_else(|| v.get("errorMsg").and_then(Value::as_str))
            .or_else(|| e.and_then(Value::as_str))
            .unwrap_or_default()
            .to_string();
        (code, msg)
    };
    if !(200..300).contains(&status) {
        let (code, msg) = parsed.as_ref().map(err_of).unwrap_or_default();
        let code = if code.is_empty() {
            format!("HTTP_{status}")
        } else {
            code
        };
        let kind = if status == 401 || status == 403 {
            ErrorKind::Auth
        } else {
            ErrorKind::Api
        };
        return Err(
            DtError::new(kind, format!("事件控制面 {path}: HTTP {status} {msg}"))
                .with_code(code)
                .with_status(status),
        );
    }
    let Some(v) = parsed else {
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        return Err(DtError::api(format!("事件控制面 {path}: 响应不是 JSON")));
    };
    let is_env = ["success", "error", "result", "errorCode", "errorMsg"]
        .iter()
        .any(|k| v.get(*k).is_some());
    if !is_env {
        return Ok(v);
    }
    let success = v.get("success").and_then(Value::as_bool);
    let has_err = v.get("error").is_some_and(|e| !e.is_null())
        || v.get("errorCode").is_some_and(|e| !e.is_null() && e != "");
    if success == Some(false) || (success.is_none() && has_err) {
        let (code, msg) = err_of(&v);
        return Err(DtError::api(format!("事件控制面 {path}: {msg}")).with_code(code));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

fn subscription_id(r: &Value) -> String {
    match r {
        Value::Array(a) => a
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        Value::String(s) => s.trim().to_string(),
        Value::Object(_) => ["subId", "subscribe_id", "subscribeId"]
            .iter()
            .find_map(|k| r.get(*k).and_then(Value::as_str))
            .unwrap_or_default()
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

fn normalize_subscription(v: Value) -> Value {
    let s = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| v.get(*k))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let status = match s(&["status"]) {
        Value::Number(n) => json!(match n.as_i64() {
            Some(1) => "active",
            Some(2) => "paused",
            Some(3) => "deleted",
            _ => "unknown",
        }),
        o => o,
    };
    json!({
        "subscribe_id": s(&["subId", "subscribe_id"]),
        "event_key": s(&["eventKey", "event_key"]),
        "rule_type": s(&["ruleType", "rule_type"]),
        "source_id": s(&["sourceId", "source_id"]),
        "status": status,
        "created_at": s(&["gmtCreate", "created_at"]),
    })
}

/* ------------------------------------------------------------------ */
/* 帧 → RawEvent → 扁平记录                                            */
/* ------------------------------------------------------------------ */

/// 收到的一条原始事件（dws `event.RawEvent`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawEvent {
    pub event_id: String,
    pub event_born_time: i64,
    pub event_type: String,
    pub subscribe_id: String,
    pub rule_type: String,
    pub data: String,
}

impl RawEvent {
    /// 去重键：EventID，否则 `type:born:sha256(data)[:8]`。
    pub fn dedup_key(&self) -> String {
        if !self.event_id.is_empty() {
            return self.event_id.clone();
        }
        let h = Sha256::digest(self.data.as_bytes());
        format!(
            "{}:{}:{}",
            self.event_type,
            self.event_born_time,
            hex::encode(&h[..8])
        )
    }
}

fn header<'a>(h: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(v) = h
            .get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(v);
        }
    }
    for k in keys {
        for (hk, hv) in h {
            if hk.eq_ignore_ascii_case(k) {
                if let Some(v) = hv.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// 大小写不敏感取字段（先精确，再忽略大小写，与 Go encoding/json 一致）。
fn get_ci<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let m = v.as_object()?;
    m.get(key).or_else(|| {
        m.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    })
}

fn parse_data_fields(data: &str) -> Value {
    let mut v: Value = serde_json::from_str(data.trim()).unwrap_or(Value::Null);
    if let Value::String(s) = &v {
        v = serde_json::from_str(s.trim()).unwrap_or(Value::Null);
    }
    v
}

fn data_str(d: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        d.get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

/// DataFrame → RawEvent（dws `rawEventFromDataFrame`）。
pub fn raw_from_frame(frame: &Value) -> RawEvent {
    let empty = Map::new();
    let h = frame
        .get("headers")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let data = frame
        .get("data")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let d = parse_data_fields(&data);
    let s = |o: Option<&str>| o.map(str::to_string);
    let event_id = s(header(h, &["eventId", "event_id"]))
        .or_else(|| data_str(&d, &["eventId", "event_id"]))
        .or_else(|| s(header(h, &["messageId", "MESSAGE_ID"])))
        .unwrap_or_default();
    let born = header(h, &["eventBornTime", "time"])
        .and_then(|x| x.parse::<i64>().ok())
        .filter(|x| *x != 0)
        .or_else(|| {
            frame
                .get("time")
                .and_then(Value::as_i64)
                .filter(|x| *x != 0)
        })
        .unwrap_or(0);
    let event_type = s(header(
        h,
        &[
            "eventType",
            "EVENT_TYPE",
            "event_type",
            "EVENT_KEY",
            "event_key",
            "eventKey",
        ],
    ))
    .or_else(|| s(header(h, &["topic", "TOPIC"]).filter(|t| *t != "*")))
    .or_else(|| data_str(&d, &["eventKey", "event_key"]))
    .or_else(|| {
        d.get("source")
            .and_then(|x| x.get("tag"))
            .and_then(Value::as_str)
            .map(str::to_string)
    })
    .unwrap_or_default();
    let subscribe_id = s(header(
        h,
        &["SUB_ID", "subscribe_id", "subscribeId", "sub_id", "subId"],
    ))
    .or_else(|| data_str(&d, &["subId", "sub_id", "subscribeId", "subscribe_id"]))
    .unwrap_or_default();
    let rule_type = s(header(h, &["RULE_TYPE", "rule_type", "ruleType"]))
        .or_else(|| data_str(&d, &["ruleType", "rule_type"]))
        .or_else(|| {
            d.get("ext")
                .and_then(|e| data_str(e, &["ruleType", "rule_type"]))
        })
        .unwrap_or_default();
    RawEvent {
        event_id,
        event_born_time: born,
        event_type,
        subscribe_id,
        rule_type,
        data,
    }
}

fn s_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn i_of(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn quoted(m: &Value) -> Value {
    json!({
        "message_id": s_of(get_ci(m, "openMessageId")),
        "conversation_id": s_of(get_ci(m, "openConversationId")),
        "sender": s_of(get_ci(m, "sender")),
        "sender_open_dingtalk_id": s_of(get_ci(m, "senderOpenDingTalkId")),
        "content": s_of(get_ci(m, "content")),
        "create_time": s_of(get_ci(m, "createTime")),
    })
}

/// 去掉 `_` `-` 后小写，用于敏感字段匹配（dws `redactSensitivePayloadFields` 的归一化）。
fn norm_key(k: &str) -> String {
    k.chars().filter(|c| *c != '_' && *c != '-').collect::<String>().to_lowercase()
}

/// 递归删除命中 `drop` 的字段。
fn redact(v: &mut Value, drop: &dyn Fn(&str) -> bool) {
    match v {
        Value::Object(m) => {
            m.retain(|k, _| !drop(&norm_key(k)));
            m.values_mut().for_each(|x| redact(x, drop));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| redact(x, drop)),
        _ => {}
    }
}

fn is_voip(t: &str) -> bool {
    t == "user_voip_call_receive_invite"
}

fn is_meeting(t: &str) -> bool {
    matches!(
        t,
        "user_meeting_started" | "user_meeting_member_joined" | "user_meeting_ended" | "user_meeting_invited"
    )
}

/// VoIP 事件：删除 roomCode，默认也删除 sdkToken（dws `redactVoIPSensitiveFields`）。
fn redact_voip(v: &mut Value, include_sdk_token: bool) {
    redact(v, &|k| k == "roomcode" || (k == "sdktoken" && !include_sdk_token));
}

/// 正整数时间（毫秒）；0 / 负数 / 缺失为 None。
fn pos_time(v: Option<&Value>) -> Option<i64> {
    v.and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok())))
        .filter(|t| *t > 0)
}

/// 会议事件扁平投影（dws `projectMeetingEvent`）。缺必填字段时输出 `projection_error`。
fn project_meeting(t: &str, payload: &Value, out: &mut Map<String, Value>) {
    let biz = s_of(payload.get("bizid"));
    let body = payload.get("body").filter(|b| b.is_object());
    let err = |out: &mut Map<String, Value>, reason: String| {
        if !biz.is_empty() {
            out.insert("biz_id".into(), json!(biz));
        }
        out.insert("projection_error".into(), json!(reason));
    };
    let Some(body) = body else {
        return err(out, "missing_required_field:body".into());
    };
    let Some(event_time) = payload.get("event_time").and_then(Value::as_i64) else {
        return err(out, "missing_required_field:event_time".into());
    };
    if biz.trim().is_empty() {
        return err(out, "missing_required_field:biz_id".into());
    }
    let status = s_of(body.get("status"));
    if status.is_empty() {
        return err(out, "missing_required_field:status".into());
    }
    let bs = |k: &str| s_of(body.get(k));
    out.insert("biz_id".into(), json!(biz));
    out.insert("event_time".into(), json!(event_time));
    let opt = |out: &mut Map<String, Value>, k: &str, v: String| {
        if !v.is_empty() {
            out.insert(k.into(), json!(v));
        }
    };
    opt(out, "corp_id", bs("corpId"));
    out.insert("status".into(), json!(status));
    opt(out, "title", bs("title"));
    opt(out, "room_code", bs("roomCode"));
    for (k, src) in [("scheduled_start_time", "scheduledStartTime"), ("scheduled_end_time", "scheduledEndTime")] {
        if let Some(v) = pos_time(body.get(src)) {
            out.insert(k.into(), json!(v));
        }
    }
    let need = |out: &mut Map<String, Value>, k: &str, v: Option<i64>| -> bool {
        match v {
            Some(v) => {
                out.insert(k.into(), json!(v));
                true
            }
            None => {
                out.insert("projection_error".into(), json!(format!("missing_required_field:{k}")));
                false
            }
        }
    };
    match t {
        "user_meeting_started" => {
            need(out, "started_time", pos_time(body.get("startedTime")));
        }
        "user_meeting_member_joined" => match body.get("member").filter(|m| m.is_object()) {
            Some(m) => {
                let mut mm = Map::new();
                if need(&mut mm, "join_time", pos_time(m.get("joinTime"))) {
                    mm.insert("nick_name".into(), json!(s_of(m.get("nickName"))));
                    out.insert("member".into(), Value::Object(mm));
                } else {
                    out.insert("projection_error".into(), json!("missing_required_field:member.join_time"));
                }
            }
            None => {
                out.insert("projection_error".into(), json!("missing_required_field:member"));
            }
        },
        "user_meeting_ended" => {
            if need(out, "created_time", pos_time(body.get("startedTime"))) {
                need(out, "end_time", pos_time(body.get("endTime")));
            }
        }
        _ => {
            let room = bs("roomId");
            if room.trim().is_empty() {
                out.insert("projection_error".into(), json!("missing_required_field:room_id"));
                return;
            }
            out.insert("room_id".into(), json!(room));
            if !need(out, "invite_time", pos_time(body.get("inviteTime"))) {
                return;
            }
            opt(out, "inviter_nick_name", bs("inviterNickName"));
            if let Some(a) = body.get("sdkAuth").filter(|a| a.is_object()) {
                let (id, uid, tok) = (s_of(a.get("appId")), s_of(a.get("appUid")), s_of(a.get("sdkToken")));
                if let Some(exp) = pos_time(a.get("expireTime")) {
                    if !id.trim().is_empty() && !uid.trim().is_empty() && !tok.trim().is_empty() {
                        out.insert("sdk_app_id".into(), json!(id.trim()));
                        out.insert("sdk_app_uid".into(), json!(uid.trim()));
                        out.insert("sdk_expire_time".into(), json!(exp));
                        out.insert("sdk_token".into(), json!(tok.trim()));
                    }
                }
            }
        }
    }
}

/// 日程变化扁平投影（dws `projectCalendarEvent`）。
fn project_calendar(payload: &Value, out: &mut Map<String, Value>) -> DtResult<()> {
    let body = payload.get("body").cloned().unwrap_or(Value::Null);
    let biz = s_of(payload.get("bizid"));
    let et = payload.get("event_time").and_then(Value::as_i64);
    let ct = s_of(body.get("changeType"));
    let cal = s_of(body.get("calendarId"));
    let eid = s_of(body.get("eventId"));
    let (Some(et), false, false, false, false) =
        (et, biz.trim().is_empty(), ct.trim().is_empty(), cal.trim().is_empty(), eid.trim().is_empty())
    else {
        return Err(DtError::api("日程事件缺少 bizid / event_time / changeType / calendarId / eventId"));
    };
    out.insert("biz_id".into(), json!(biz));
    out.insert("event_time".into(), json!(et));
    out.insert("change_type".into(), json!(ct));
    out.insert("calendar_id".into(), json!(cal));
    out.insert("calendar_event_id".into(), json!(eid));
    let op = s_of(body.get("operatorUid"));
    if !op.is_empty() {
        out.insert("operator_uid".into(), json!(op));
    }
    Ok(())
}

/// 不扁平时的传输信封（dws `transport.Event` 的 JSON 形态）。VoIP / 会议的敏感字段会先删除。
pub fn transport_record(ev: &RawEvent, include_voip_sdk_token: bool) -> Value {
    let mut data = ev.data.clone();
    if is_voip(&ev.event_type) || is_meeting(&ev.event_type) {
        if let Ok(mut d) = serde_json::from_str::<Value>(ev.data.trim()) {
            if let Some(p) = d.get_mut("payload") {
                if is_voip(&ev.event_type) {
                    redact_voip(p, include_voip_sdk_token);
                } else {
                    redact(p, &|k| k == "receivers" || k == "sdktoken");
                }
            }
            data = d.to_string();
        }
    }
    let mut m = Map::new();
    m.insert("type".into(), json!("EVENT"));
    m.insert("event_id".into(), json!(ev.event_id));
    m.insert("event_born_time".into(), json!(ev.event_born_time));
    m.insert("event_type".into(), json!(ev.event_type));
    if !ev.subscribe_id.is_empty() {
        m.insert("subscribe_id".into(), json!(ev.subscribe_id));
    }
    if !ev.rule_type.is_empty() {
        m.insert("rule_type".into(), json!(ev.rule_type));
    }
    m.insert("data".into(), json!(data));
    m.insert("received_at_unix_ms".into(), json!(chrono::Utc::now().timestamp_millis()));
    Value::Object(m)
}

/// RawEvent → 与 `dws event +listen-im -f ndjson` 相同的扁平记录（dws `personal.ProjectOutput`）。
pub fn project(ev: &RawEvent) -> DtResult<Value> {
    project_with(ev, false)
}

/// 同 [`project`]；`include_voip_sdk_token` 为 true 时保留 VoIP 事件的 sdkToken。
///
/// IM 消息 / 已读 / 撤回 / 表情、会议、日程事件投影成稳定的顶层字段；其他事件（审批、待办、
/// 宜搭、AI 表格、文档、好友、听记、群成员变化、应用事件等）保留原始 `payload`。
pub fn project_with(ev: &RawEvent, include_voip_sdk_token: bool) -> DtResult<Value> {
    let mut d: Value = Value::String(ev.data.trim().to_string());
    for _ in 0..3 {
        match &d {
            Value::String(s) => match serde_json::from_str::<Value>(s.trim()) {
                Ok(v) => d = v,
                Err(_) => break,
            },
            _ => break,
        }
    }
    if !d.is_object() {
        return Err(DtError::api("事件 data 不是 JSON 对象"));
    }
    let event_type = if ev.event_type.is_empty() {
        s_of(get_ci(&d, "eventKey"))
    } else {
        ev.event_type.clone()
    };
    let event_id = Some(s_of(get_ci(&d, "eventId")))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ev.event_id.clone());
    let ts = Some(i_of(get_ci(&d, "occurredAtMs")))
        .filter(|t| *t != 0)
        .unwrap_or(ev.event_born_time);
    let sub = if ev.subscribe_id.is_empty() {
        s_of(get_ci(&d, "subId"))
    } else {
        ev.subscribe_id.clone()
    };
    let payload = get_ci(&d, "payload")
        .filter(|p| p.as_object().is_some_and(|m| !m.is_empty()))
        .ok_or_else(|| DtError::api("事件缺少 payload"))?;
    let empty = Value::Object(Map::new());
    let body = match get_ci(payload, "body").filter(|b| b.as_object().is_some_and(|m| !m.is_empty())) {
        Some(b) => b,
        None if event_type.starts_with("user_im_message_") => {
            return Err(DtError::api("事件缺少 payload.body"))
        }
        None => &empty,
    };
    let event_time = i_of(get_ci(payload, "event_time"));
    let b = |k: &str| s_of(get_ci(body, k));

    let mut out = Map::new();
    out.insert("type".into(), json!(event_type));
    out.insert("event_id".into(), json!(event_id));
    out.insert("timestamp".into(), json!(ts));
    out.insert("subscribe_id".into(), json!(sub));

    if event_type.starts_with("user_im_message_receive_") {
        out.insert("message_id".into(), json!(b("openMessageId")));
        out.insert("conversation_id".into(), json!(b("openConversationId")));
        out.insert("sender".into(), json!(b("sender")));
        out.insert(
            "sender_open_dingtalk_id".into(),
            json!(b("senderOpenDingTalkId")),
        );
        out.insert("content".into(), json!(b("content")));
        out.insert("create_time".into(), json!(b("createTime")));
        out.insert("event_time".into(), json!(event_time));
        if let Some(q) = get_ci(body, "quotedMessage").filter(|q| q.is_object()) {
            out.insert("quoted_message".into(), quoted(q));
        }
        if let Some(Value::Array(f)) = get_ci(body, "forwardMessages") {
            if !f.is_empty() {
                out.insert(
                    "forward_messages".into(),
                    Value::Array(f.iter().filter(|x| x.is_object()).map(quoted).collect()),
                );
            }
        }
    } else if event_type.starts_with("user_im_message_read_") {
        out.insert("message_id".into(), json!(b("openMessageId")));
        out.insert("conversation_id".into(), json!(b("openConversationId")));
        out.insert("reader".into(), json!(b("reader")));
        out.insert(
            "reader_open_dingtalk_id".into(),
            json!(b("readerOpenDingTalkId")),
        );
        out.insert("sender".into(), json!(b("sender")));
        out.insert(
            "sender_open_dingtalk_id".into(),
            json!(b("senderOpenDingTalkId")),
        );
        out.insert("read_time".into(), json!(b("msgReadTime")));
        out.insert("event_time".into(), json!(event_time));
    } else if event_type.starts_with("user_im_message_recall_") {
        out.insert("message_id".into(), json!(b("openMessageId")));
        out.insert("conversation_id".into(), json!(b("openConversationId")));
        out.insert("recaller".into(), json!(b("recaller")));
        out.insert(
            "recaller_open_dingtalk_id".into(),
            json!(b("recallerOpenDingTalkId")),
        );
        out.insert("sender".into(), json!(b("sender")));
        out.insert(
            "sender_open_dingtalk_id".into(),
            json!(b("senderOpenDingTalkId")),
        );
        out.insert("recall_time".into(), json!(b("msgRecallTime")));
        out.insert("event_time".into(), json!(event_time));
    } else if event_type.starts_with("user_im_message_reaction_") {
        out.insert("message_id".into(), json!(b("openSourceMessageId")));
        out.insert("conversation_id".into(), json!(b("openConversationId")));
        out.insert("operator".into(), json!(b("oper")));
        out.insert(
            "operator_open_dingtalk_id".into(),
            json!(s_of(body.get("operOpenDingtalkId"))),
        );
        out.insert("reaction_name".into(), json!(b("emotionName")));
        out.insert("reaction_text".into(), json!(b("emotionText")));
        out.insert("operation_type".into(), json!(b("operateType")));
        out.insert("operation_time".into(), json!(b("operateTime")));
        out.insert("sender".into(), json!(b("sender")));
        out.insert(
            "sender_open_dingtalk_id".into(),
            json!(b("senderOpenDingTalkId")),
        );
        out.insert("event_time".into(), json!(event_time));
    } else if is_meeting(&event_type) {
        project_meeting(&event_type, payload, &mut out);
    } else if event_type == "user_calendar_event_changed" {
        project_calendar(payload, &mut out)?;
    } else if is_voip(&event_type) {
        let mut p = payload.clone();
        redact_voip(&mut p, include_voip_sdk_token);
        out.insert("payload".into(), p);
    } else {
        out.insert("payload".into(), payload.clone());
    }
    Ok(Value::Object(out))
}

/// 固定容量的去重集合。
pub struct Dedup {
    cap: usize,
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl Dedup {
    pub fn new(cap: usize) -> Dedup {
        Dedup {
            cap: cap.max(1),
            order: VecDeque::new(),
            set: HashSet::new(),
        }
    }

    /// 已见过返回 true；否则记录并返回 false。
    pub fn seen(&mut self, key: &str) -> bool {
        if self.set.contains(key) {
            return true;
        }
        if self.order.len() >= self.cap {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        self.order.push_back(key.to_string());
        self.set.insert(key.to_string());
        false
    }
}

/* ------------------------------------------------------------------ */
/* WebSocket                                                           */
/* ------------------------------------------------------------------ */

/// 帧处理结果。
#[derive(Debug, PartialEq)]
pub enum FrameAction {
    /// 回复后继续。
    Reply(Value),
    /// 回复，并上报这条事件。
    Event(Value, RawEvent),
    /// 回复后重连（服务端要求）。
    Reconnect(Value),
}

fn frame_reply(code: u16, message_id: &str, message: &str, data: &str) -> Value {
    json!({
        "code": code,
        "headers": { "contentType": "application/json", "messageId": message_id },
        "message": message,
        "data": data,
    })
}

/// 处理一帧文本（dws `handleFrame`）。解析失败返回 None（跳过，不断开）。
pub fn handle_frame(text: &str) -> Option<FrameAction> {
    let f: Value = serde_json::from_str(text).ok()?;
    let empty = Map::new();
    let h = f
        .get("headers")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mid = h
        .get("messageId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let ty = f.get("type").and_then(Value::as_str).unwrap_or_default();
    if ty.eq_ignore_ascii_case("SYSTEM") {
        let topic = h.get("topic").and_then(Value::as_str).unwrap_or_default();
        let data = f.get("data").and_then(Value::as_str).unwrap_or_default();
        return Some(match topic {
            "ping" => FrameAction::Reply(frame_reply(200, mid, "ok", data)),
            "disconnect" => FrameAction::Reconnect(frame_reply(200, mid, "", "")),
            _ => FrameAction::Reply(frame_reply(404, mid, "", "")),
        });
    }
    let raw = raw_from_frame(&f);
    Some(FrameAction::Event(
        frame_reply(
            200,
            mid,
            "",
            "{\"status\":\"SUCCESS\",\"message\":\"success\"}",
        ),
        raw,
    ))
}

fn endpoint_with_ticket(endpoint: &str, ticket: &str) -> DtResult<String> {
    let mut u =
        url::Url::parse(endpoint).map_err(|_| DtError::api("Stream endpoint 不是合法 URL"))?;
    if !matches!(u.scheme(), "ws" | "wss") || u.host_str().is_none_or(str::is_empty) {
        return Err(DtError::api("Stream endpoint 必须是 ws/wss"));
    }
    if !u.query_pairs().any(|(k, _)| k == "ticket") {
        u.query_pairs_mut().append_pair("ticket", ticket);
    }
    Ok(u.to_string())
}

/// 流状态通知。
#[derive(Debug, Clone)]
pub enum StreamState {
    Connected,
    Reconnecting {
        reason: String,
        delay: Duration,
    },
    /// 不可重试的错误（票据 4xx 等）。上层决定是否再试。
    Fatal(String),
}

/// 连接一次并读到断开为止。返回 (是否处理过帧, 错误)。
async fn run_connection(
    client: &EventClient,
    events: &mpsc::UnboundedSender<RawEvent>,
    states: &mpsc::UnboundedSender<StreamState>,
    stop: &mut watch::Receiver<bool>,
) -> (bool, DtError) {
    let (endpoint, ticket) = match client.ticket().await {
        Ok(x) => x,
        Err(e) => return (false, e),
    };
    let url = match endpoint_with_ticket(&endpoint, &ticket) {
        Ok(u) => u,
        Err(e) => return (false, e),
    };
    let ws = match tokio::time::timeout(
        Duration::from_secs(20),
        tokio_tungstenite::connect_async(url),
    )
    .await
    {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(e)) => {
            return (
                false,
                DtError::network(format!("连接 Stream 失败: {}", redact_ws(&e.to_string()))),
            )
        }
        Err(_) => return (false, DtError::network("连接 Stream 超时")),
    };
    let _ = states.send(StreamState::Connected);
    let (mut sink, mut stream) = ws.split();
    let mut handled = false;
    let mut ping = tokio::time::interval(CLIENT_PING);
    ping.tick().await;
    // 空闲计时以"最后一次收到任何帧（含 Pong）"为准；客户端发 ping 不重置它。
    let idle = tokio::time::sleep(IDLE_TIMEOUT);
    tokio::pin!(idle);
    loop {
        let next = tokio::select! {
            _ = stop.changed() => {
                let _ = sink.send(WsMessage::Close(None)).await;
                return (handled, DtError::network("stopped"));
            }
            _ = ping.tick() => {
                if sink.send(WsMessage::Ping(Vec::new())).await.is_err() {
                    return (handled, DtError::network("发送 ping 失败"));
                }
                continue;
            }
            _ = &mut idle => return (handled, DtError::network("Stream 长时间无数据")),
            r = stream.next() => r,
        };
        let msg = match next {
            None => return (handled, DtError::network("Stream 连接已关闭")),
            Some(Err(e)) => {
                return (
                    handled,
                    DtError::network(format!("Stream 读取失败: {}", redact_ws(&e.to_string()))),
                )
            }
            Some(Ok(m)) => m,
        };
        idle.as_mut()
            .reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
        let text = match msg {
            WsMessage::Text(t) => t,
            WsMessage::Close(_) => return (handled, DtError::network("服务端关闭了 Stream")),
            _ => continue,
        };
        let Some(action) = handle_frame(&text) else {
            continue;
        };
        handled = true;
        let (reply, reconnect) = match action {
            FrameAction::Reply(r) => (r, false),
            FrameAction::Reconnect(r) => (r, true),
            FrameAction::Event(r, raw) => {
                let _ = events.send(raw);
                (r, false)
            }
        };
        if sink.send(WsMessage::Text(reply.to_string())).await.is_err() {
            return (handled, DtError::network("回复 ACK 失败"));
        }
        if reconnect {
            let _ = sink.send(WsMessage::Close(None)).await;
            return (handled, DtError::network("服务端要求重连"));
        }
    }
}

fn redact_ws(s: &str) -> String {
    match s.find("ticket=") {
        Some(i) => format!("{}ticket=<redacted>", &s[..i]),
        None => s.to_string(),
    }
}

fn retryable(e: &DtError) -> bool {
    match e.kind {
        ErrorKind::Network => true,
        ErrorKind::Api => e
            .http_status
            .is_none_or(|s| s == 408 || s == 429 || s >= 500),
        _ => false,
    }
}

/// 长连接循环：断线指数退避重连（1s → 30s），每次重连重新取票。`stop` 置 true 时退出。
pub async fn run_stream(
    client: Arc<EventClient>,
    events: mpsc::UnboundedSender<RawEvent>,
    states: mpsc::UnboundedSender<StreamState>,
    mut stop: watch::Receiver<bool>,
) {
    let mut backoff = RECONNECT_MIN;
    loop {
        if *stop.borrow() {
            return;
        }
        let (handled, err) = run_connection(&client, &events, &states, &mut stop).await;
        if *stop.borrow() {
            return;
        }
        if handled {
            backoff = RECONNECT_MIN;
        }
        let delay = if retryable(&err) {
            // 加抖动：服务端整体重启时，多个实例不会在同一时刻一起重连
            let wait = crate::util::jitter(backoff);
            let _ = states.send(StreamState::Reconnecting {
                reason: err.to_string(),
                delay: wait,
            });
            wait
        } else {
            let _ = states.send(StreamState::Fatal(err.to_string()));
            Duration::from_secs(60)
        };
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(delay) => {}
        }
        backoff = if backoff >= RECONNECT_MAX || backoff > RECONNECT_MAX / 2 {
            RECONNECT_MAX
        } else {
            backoff * 2
        };
    }
}

/* ------------------------------------------------------------------ */
/* EventHub：一条连接 + 多个订阅                                        */
/* ------------------------------------------------------------------ */

/// Hub 输出。
#[derive(Debug, Clone)]
pub enum HubEvent {
    /// 一条路由到某个监听的扁平记录。
    Record {
        listener: u64,
        kind: String,
        record: Value,
    },
    State(StreamState),
    Warn(String),
}

#[derive(Debug, Clone)]
struct Route {
    listener: u64,
    kind: String,
    event_key: String,
    flatten: bool,
    include_voip_sdk_token: bool,
}

fn route_for(routes: &Mutex<HashMap<String, Route>>, raw: &RawEvent) -> Option<Route> {
    let r = routes.lock().unwrap();
    if raw.subscribe_id.is_empty() {
        r.values().find(|x| x.event_key == raw.event_type).cloned()
    } else {
        r.get(&raw.subscribe_id)
            .filter(|x| raw.event_type.is_empty() || x.event_key == raw.event_type)
            .cloned()
    }
}

fn deliver(
    dedup: &mut Dedup,
    out: &mpsc::UnboundedSender<HubEvent>,
    raw: RawEvent,
    route: Route,
) {
    if dedup.seen(&raw.dedup_key()) {
        return;
    }
    let projected = if route.flatten {
        project_with(&raw, route.include_voip_sdk_token)
    } else {
        Ok(transport_record(&raw, route.include_voip_sdk_token))
    };
    match projected {
        Ok(record) => {
            let _ = out.send(HubEvent::Record {
                listener: route.listener,
                kind: route.kind,
                record,
            });
        }
        Err(e) => {
            let _ = out.send(HubEvent::Warn(format!(
                "事件投影失败 event_id={} type={}: {e}",
                raw.event_id, raw.event_type
            )));
        }
    }
}

/// 事件消费循环：去重 → 按订阅路由 → 投影 → 发给 Hub 的输出。
///
/// 服务端可能在 create_subscription 返回、路由写入之前就推事件（这时已 ACK，不会重投）。
/// 查不到路由的事件先缓存（最多 [`PENDING_CAP`] 条、[`PENDING_TTL`]），路由更新后重放；
/// 去重只在真正投递时记账，免得重放被当成重复。
async fn consume_events(
    mut erx: mpsc::UnboundedReceiver<RawEvent>,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    routes_changed: Arc<tokio::sync::Notify>,
    out: mpsc::UnboundedSender<HubEvent>,
    dedup_cap: usize,
) {
    let mut dedup = Dedup::new(dedup_cap);
    let mut pending: VecDeque<(tokio::time::Instant, RawEvent)> = VecDeque::new();
    loop {
        tokio::select! {
            raw = erx.recv() => {
                let Some(raw) = raw else { break };
                match route_for(&routes, &raw) {
                    Some(route) => deliver(&mut dedup, &out, raw, route),
                    None => {
                        if pending.len() >= PENDING_CAP {
                            pending.pop_front();
                        }
                        pending.push_back((tokio::time::Instant::now(), raw));
                    }
                }
            }
            _ = routes_changed.notified() => {}
        }
        if !pending.is_empty() {
            let now = tokio::time::Instant::now();
            for (at, raw) in std::mem::take(&mut pending) {
                if now.duration_since(at) > PENDING_TTL {
                    continue;
                }
                match route_for(&routes, &raw) {
                    Some(route) => deliver(&mut dedup, &out, raw, route),
                    None => pending.push_back((at, raw)),
                }
            }
        }
    }
}

/// 一个身份共用一条 Stream 连接；每个监听（ListenSpec）往里加自己的订阅。
pub struct EventHub {
    client: Arc<EventClient>,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    routes_changed: Arc<tokio::sync::Notify>,
    out: mpsc::UnboundedSender<HubEvent>,
    stop_tx: watch::Sender<bool>,
    started: Mutex<bool>,
    state_file: Option<PathBuf>,
}

impl EventHub {
    /// `state_file`：记录本进程创建的订阅，下次启动时先取消上次异常退出遗留的订阅。
    pub fn new(
        client: Arc<EventClient>,
        state_file: Option<PathBuf>,
    ) -> (Arc<EventHub>, mpsc::UnboundedReceiver<HubEvent>) {
        let (out, rx) = mpsc::unbounded_channel();
        let (stop_tx, _) = watch::channel(false);
        (
            Arc::new(EventHub {
                client,
                routes: Arc::new(Mutex::new(HashMap::new())),
                routes_changed: Arc::new(tokio::sync::Notify::new()),
                out,
                stop_tx,
                started: Mutex::new(false),
                state_file,
            }),
            rx,
        )
    }

    pub fn client(&self) -> &Arc<EventClient> {
        &self.client
    }

    /// 是否已 `shutdown`。
    pub fn is_stopped(&self) -> bool {
        *self.stop_tx.borrow()
    }

    /// 订阅停止信号：`shutdown` 后值变为 true。
    pub fn stop_signal(&self) -> watch::Receiver<bool> {
        self.stop_tx.subscribe()
    }

    /// 取消上次遗留的订阅（读 state_file）。
    pub async fn cleanup_leftovers(&self) {
        let Some(f) = &self.state_file else { return };
        let ids: Vec<String> = std::fs::read_to_string(f)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for id in ids.iter().rev() {
            if let Err(e) = self.client.cancel_subscription(id).await {
                let _ = self
                    .out
                    .send(HubEvent::Warn(format!("清理遗留订阅 {id} 失败: {e}")));
            }
        }
        self.persist();
    }

    fn persist(&self) {
        let Some(f) = &self.state_file else { return };
        // 持锁写：并发 subscribe 时旧快照不会后写覆盖新快照（文件很小，持锁时间很短）
        let routes = self.routes.lock().unwrap();
        let ids: Vec<&String> = routes.keys().collect();
        if ids.is_empty() {
            let _ = std::fs::remove_file(f);
        } else if let Ok(s) = serde_json::to_string(&ids) {
            // 原子替换：写到一半崩溃不会留下解析不了的文件，下次仍能清理遗留订阅
            let _ = super::auth::atomic_write(f, s.as_bytes());
        }
    }

    /// 启动连接和消费任务（只执行一次）。需在 tokio 运行时内调用。
    pub fn start(self: &Arc<Self>) {
        let mut started = self.started.lock().unwrap();
        if *started {
            return;
        }
        *started = true;
        let (etx, erx) = mpsc::unbounded_channel::<RawEvent>();
        let (stx, mut srx) = mpsc::unbounded_channel::<StreamState>();
        tokio::spawn(run_stream(
            self.client.clone(),
            etx,
            stx,
            self.stop_tx.subscribe(),
        ));
        let out = self.out.clone();
        tokio::spawn(async move {
            while let Some(s) = srx.recv().await {
                let _ = out.send(HubEvent::State(s));
            }
        });
        let dedup_cap = std::env::var("DWS_EVENT_DEDUP_LRU")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEDUP_CAPACITY);
        tokio::spawn(consume_events(
            erx,
            self.routes.clone(),
            self.routes_changed.clone(),
            self.out.clone(),
            dedup_cap,
        ));
    }

    /// 为一个监听创建订阅。任何一个失败都会逆序回滚已创建的。
    pub async fn subscribe(&self, listener: u64, plan: &ListenPlan) -> DtResult<Vec<String>> {
        let mut created: Vec<String> = Vec::new();
        for item in &plan.items {
            match self
                .client
                .create_subscription(item, plan.filter.as_ref())
                .await
            {
                Ok(id) => {
                    if created.contains(&id) {
                        continue;
                    }
                    self.routes.lock().unwrap().insert(
                        id.clone(),
                        Route {
                            listener,
                            kind: plan.kind.clone(),
                            event_key: item.event_key.clone(),
                            flatten: plan.flatten,
                            include_voip_sdk_token: plan.include_voip_sdk_token,
                        },
                    );
                    created.push(id);
                    self.routes_changed.notify_one();
                    self.persist();
                }
                Err(e) => {
                    for id in created.iter().rev() {
                        self.routes.lock().unwrap().remove(id);
                        let _ = self.client.cancel_subscription(id).await;
                    }
                    self.persist();
                    return Err(e);
                }
            }
        }
        Ok(created)
    }

    /// 取消一个监听的全部订阅。
    pub async fn unsubscribe(&self, listener: u64) {
        let ids: Vec<String> = {
            let r = self.routes.lock().unwrap();
            r.iter()
                .filter(|(_, v)| v.listener == listener)
                .map(|(k, _)| k.clone())
                .collect()
        };
        self.cancel_ids(ids).await;
    }

    async fn cancel_ids(&self, ids: Vec<String>) {
        for id in ids.iter().rev() {
            let r =
                tokio::time::timeout(CONTROL_TIMEOUT, self.client.cancel_subscription(id)).await;
            match r {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let _ = self
                        .out
                        .send(HubEvent::Warn(format!("取消订阅 {id} 失败: {e}")));
                }
                Err(_) => {
                    let _ = self.out.send(HubEvent::Warn(format!("取消订阅 {id} 超时")));
                }
            }
            self.routes.lock().unwrap().remove(id);
        }
        self.persist();
    }

    /// 断开连接并取消全部订阅。
    pub async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        let ids: Vec<String> = self.routes.lock().unwrap().keys().cloned().collect();
        self.cancel_ids(ids).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_all_direct() {
        let p = compile_plan(
            "all-direct",
            &["message".into()],
            &ListenTarget::default(),
            None,
        )
        .unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].event_key, EVENT_ALL_SINGLE_CHAT);
        assert_eq!(p.items[0].rule_type, "all");
        assert_eq!(serde_json::to_string(&p.items[0].rule_param).unwrap(), "{}");
        assert!(compile_plan(
            "all-direct",
            &["reaction".into()],
            &ListenTarget::default(),
            None
        )
        .is_err());
    }

    #[test]
    fn plan_sender_and_group() {
        let t = ListenTarget {
            user_id: Some("007".into()),
            ..Default::default()
        };
        let p = compile_plan("sender", &["message".into(), "recall".into()], &t, None).unwrap();
        assert_eq!(p.items[0].rule_type, "sender");
        assert_eq!(p.items[1].event_key, EVENT_RECALL_O2O);
        assert_eq!(p.items[1].rule_type, "singleChat");
        assert_eq!(
            serde_json::to_string(&p.items[0].rule_param).unwrap(),
            r#"{"targetUid":"007","targetUidType":"staffId"}"#
        );
        let g = ListenTarget {
            chat_id: Some("cid1".into()),
            ..Default::default()
        };
        let p = compile_plan("group", &[], &g, Some("a, b")).unwrap();
        assert_eq!(p.items[0].event_key, EVENT_IN_CHAT);
        assert_eq!(p.filter.unwrap()["value"], json!(["a", "b"]));
        assert!(compile_plan("group", &[], &ListenTarget::default(), None).is_err());
        assert!(compile_plan("at-me", &[], &g, None).is_err());
    }

    #[test]
    fn idem_key_shape() {
        let ident = Identity {
            corp_id: "c".into(),
            user_id: "u".into(),
            client_id: "cl".into(),
            source_id: "open".into(),
        };
        let p = compile_plan("all-direct", &[], &ListenTarget::default(), None).unwrap();
        let k = idempotency_key(&ident, &p.items[0], None);
        assert!(k.starts_with("dws-cli-"));
        assert_eq!(k.len(), "dws-cli-".len() + 16);
        assert_eq!(k, idempotency_key(&ident, &p.items[0], None));
    }

    #[test]
    fn frames() {
        let ping = r#"{"specVersion":"1.0","type":"SYSTEM","headers":{"topic":"ping","messageId":"m1"},"data":"{\"opaque\":1}"}"#;
        assert_eq!(
            handle_frame(ping).unwrap(),
            FrameAction::Reply(
                json!({"code":200,"headers":{"contentType":"application/json","messageId":"m1"},"message":"ok","data":"{\"opaque\":1}"})
            )
        );
        let disc =
            r#"{"type":"SYSTEM","headers":{"topic":"disconnect","messageId":"m2"},"data":""}"#;
        assert!(matches!(
            handle_frame(disc).unwrap(),
            FrameAction::Reconnect(_)
        ));
        let other = r#"{"type":"SYSTEM","headers":{"topic":"x","messageId":"m3"},"data":""}"#;
        match handle_frame(other).unwrap() {
            FrameAction::Reply(r) => assert_eq!(r["code"], 404),
            o => panic!("{o:?}"),
        }
        assert!(handle_frame("not json").is_none());
    }

    #[test]
    fn event_frame_and_projection() {
        let data = json!({
            "eventId": "data-event", "eventKey": EVENT_MENTION, "occurredAtMs": 1783483236995u64, "subId": "data-sub",
            "payload": { "body": {
                "createTime": "2026-07-08 12:00:35", "sender": "测试用户甲", "openMessageId": "msg-1",
                "senderOpenDingTalkId": "open-user-1", "openConversationId": "cid-1", "content": "在吗",
                "quotedMessage": { "openMessageId": "q1", "content": "原文" }
            }, "event_time": 1783483235983u64 }
        });
        let frame = json!({
            "specVersion": "1.0", "type": "EVENT",
            "headers": { "messageId": "fm1", "SUB_ID": "sub-h", "EVENT_TYPE": EVENT_MENTION, "time": "1783483236000" },
            "data": data.to_string()
        });
        let a = handle_frame(&frame.to_string()).unwrap();
        let FrameAction::Event(reply, raw) = a else {
            panic!()
        };
        assert_eq!(
            reply["data"],
            "{\"status\":\"SUCCESS\",\"message\":\"success\"}"
        );
        assert_eq!(raw.subscribe_id, "sub-h");
        assert_eq!(raw.event_type, EVENT_MENTION);
        assert_eq!(raw.event_id, "data-event");
        let rec = project(&raw).unwrap();
        let keys: Vec<&String> = rec.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "type",
                "event_id",
                "timestamp",
                "subscribe_id",
                "message_id",
                "conversation_id",
                "sender",
                "sender_open_dingtalk_id",
                "content",
                "create_time",
                "event_time",
                "quoted_message"
            ]
        );
        assert_eq!(rec["content"], "在吗");
        assert_eq!(rec["timestamp"], 1783483236995u64);
        assert_eq!(rec["event_time"], 1783483235983u64);
        assert_eq!(rec["quoted_message"]["message_id"], "q1");
        assert_eq!(rec["quoted_message"]["sender"], "");
    }

    #[test]
    fn reaction_projection() {
        let raw = RawEvent {
            event_type: EVENT_REACTION_GROUP.into(),
            subscribe_id: "s".into(),
            data: json!({ "eventId": "e", "payload": { "body": {
                "openSourceMessageId": "m", "oper": "张三", "operOpenDingtalkId": "Dop",
                "emotionName": "赞", "operateType": "add", "senderOpenDingTalkId": "Dsrc"
            }}})
            .to_string(),
            ..Default::default()
        };
        let r = project(&raw).unwrap();
        assert_eq!(r["message_id"], "m");
        assert_eq!(r["operator_open_dingtalk_id"], "Dop");
        assert_eq!(r["reaction_name"], "赞");
        assert_eq!(r["sender_open_dingtalk_id"], "Dsrc");
        assert!(project(&RawEvent {
            data: "{}".into(),
            ..Default::default()
        })
        .is_err());
    }

    #[test]
    fn envelope_and_ids() {
        assert_eq!(
            subscription_id(
                &decode_envelope("/x", 200, r#"{"success":true,"result":["s1"]}"#).unwrap()
            ),
            "s1"
        );
        assert_eq!(
            subscription_id(
                &decode_envelope("/x", 200, r#"{"success":true,"result":{"subId":"s2"}}"#).unwrap()
            ),
            "s2"
        );
        let e = decode_envelope(
            "/x",
            200,
            r#"{"success":false,"errorCode":"NOT_FOUND","errorMsg":"gone"}"#,
        )
        .unwrap_err();
        assert_eq!(e.code.as_deref(), Some("NOT_FOUND"));
        let e = decode_envelope("/x", 401, "").unwrap_err();
        assert_eq!(e.code.as_deref(), Some("HTTP_401"));
        assert_eq!(e.kind, ErrorKind::Auth);
    }

    #[test]
    fn ticket_url() {
        assert_eq!(
            endpoint_with_ticket("wss://s.example.com/connect?x=1", "t k").unwrap(),
            "wss://s.example.com/connect?x=1&ticket=t+k"
        );
        assert!(endpoint_with_ticket("https://x/", "t").is_err());
    }

    #[test]
    fn rule_params() {
        let o = RuleOptions::default();
        let p = build_rule_param("user_oa_approval_task_created", &o).unwrap();
        assert_eq!((p.rule_type.as_str(), p.rule_param.unwrap().len()), ("all", 0));
        // 应用事件：filterRule 留空
        let p = build_rule_param("app_user_order_created", &o).unwrap();
        assert_eq!(p.rule_type, "all");
        assert!(p.rule_param.is_none());
        // 待办：默认三种角色、固定顺序
        let p = build_rule_param("user_todo_task_create", &o).unwrap();
        assert_eq!(p.rule_param.unwrap()["roleTypes"], json!(["creator", "executor", "participant"]));
        let t = RuleOptions { role_types: vec!["participant,creator".into()], ..Default::default() };
        assert_eq!(build_rule_param("user_todo_task_update", &t).unwrap().rule_param.unwrap()["roleTypes"], json!(["creator", "participant"]));
        // 群事件必须给 group_id
        assert!(build_rule_param("user_im_group_member_added", &o).is_err());
        let g = RuleOptions { group_id: Some("cidAAAABBBBCCCC".into()), ..Default::default() };
        let p = build_rule_param("user_im_group_member_added", &g).unwrap();
        assert_eq!(serde_json::to_string(&p.rule_param).unwrap(), r#"{"openConversationId":"cidAAAABBBBCCCC"}"#);
        assert!(build_rule_param("user_oa_approval_task_created", &g).is_err());
        // 日程：排序去重
        let c = RuleOptions { change_types: Some(vec!["eventUpdated".into(), "eventCreated".into(), "eventCreated".into()]), ..Default::default() };
        assert_eq!(build_rule_param("user_calendar_event_changed", &c).unwrap().rule_param.unwrap()["changeTypes"], json!(["eventCreated", "eventUpdated"]));
        assert!(build_rule_param("user_calendar_event_changed", &RuleOptions { change_types: Some(vec!["x".into()]), ..Default::default() }).is_err());
        // 文档事件
        assert!(build_rule_param("user_drive_node_create", &o).is_err());
        let d = RuleOptions { resource_type: Some("my_file".into()), ..Default::default() };
        assert_eq!(build_rule_param("user_drive_node_create", &d).unwrap().rule_type, "resource");
        // 单聊类：二选一
        let u = RuleOptions { user_id: Some("007".into()), ..Default::default() };
        assert_eq!(build_rule_param("user_im_message_read_o2o", &u).unwrap().rule_param.unwrap()["targetUidType"], "staffId");
        assert!(build_rule_param("user_im_message_read_o2o", &o).is_err());
        assert!(build_rule_param("user_oa_approval_task_created", &RuleOptions { rule_type: Some("group".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn filters() {
        assert_eq!(build_filter(None, None), None);
        assert_eq!(build_filter(None, Some("a, ,b")).unwrap()["value"], json!(["a", "b"]));
        let f = build_filter(Some(&json!({ "field": "sender", "op": "eq", "value": "x" })), Some("k")).unwrap();
        assert_eq!(f["and"][0]["field"], "payload.body.sender");
        assert_eq!(f["and"][1]["field"], "payload.body.content");
    }

    #[test]
    fn other_projections() {
        // 审批：没有 body 也能投影，保留 payload
        let r = project(&RawEvent {
            event_type: "user_oa_approval_task_created".into(),
            data: json!({ "eventId": "e", "payload": { "processInstanceId": "p1" } }).to_string(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(r["payload"]["processInstanceId"], "p1");
        // 会议邀请
        let inv = json!({ "eventId": "e", "payload": { "bizid": "b1", "event_time": 5, "body": {
            "status": "OPEN", "roomId": "R", "inviteTime": 9, "roomCode": "007", "receivers": ["x"],
            "sdkAuth": { "appId": "A", "appUid": "U", "sdkToken": "T", "expireTime": 99 } } } });
        let raw = RawEvent { event_type: "user_meeting_invited".into(), data: inv.to_string(), ..Default::default() };
        let r = project(&raw).unwrap();
        assert_eq!((r["room_id"].as_str(), r["invite_time"].as_i64(), r["sdk_token"].as_str()), (Some("R"), Some(9), Some("T")));
        assert_eq!(r["room_code"], "007");
        assert!(r.get("projection_error").is_none());
        // 传输信封里 sdkToken / receivers 被删掉
        let t = transport_record(&raw, false);
        let d: Value = serde_json::from_str(t["data"].as_str().unwrap()).unwrap();
        assert!(d["payload"]["body"].get("receivers").is_none());
        assert!(d["payload"]["body"]["sdkAuth"].get("sdkToken").is_none());
        // 缺 room_id
        let bad = json!({ "payload": { "bizid": "b", "event_time": 1, "body": { "status": "OPEN" } } });
        let r = project(&RawEvent { event_type: "user_meeting_invited".into(), data: bad.to_string(), ..Default::default() }).unwrap();
        assert_eq!(r["projection_error"], "missing_required_field:room_id");
        // VoIP：默认删 sdkToken 和 roomCode
        let v = json!({ "payload": { "body": { "roomCode": "1", "sdk_token": "s", "x": 1 } } });
        let raw = RawEvent { event_type: "user_voip_call_receive_invite".into(), data: v.to_string(), ..Default::default() };
        assert_eq!(project(&raw).unwrap()["payload"]["body"], json!({ "x": 1 }));
        assert_eq!(project_with(&raw, true).unwrap()["payload"]["body"], json!({ "sdk_token": "s", "x": 1 }));
        // 日程
        let c = json!({ "payload": { "bizid": "b", "event_time": 3, "body": { "changeType": "eventCreated", "calendarId": "primary", "eventId": "ev", "operatorUid": 12 } } });
        let r = project(&RawEvent { event_type: "user_calendar_event_changed".into(), data: c.to_string(), ..Default::default() }).unwrap();
        assert_eq!((r["calendar_event_id"].as_str(), r["operator_uid"].as_str()), (Some("ev"), Some("12")));
    }

    #[test]
    fn dedup() {
        let mut d = Dedup::new(2);
        assert!(!d.seen("a"));
        assert!(d.seen("a"));
        assert!(!d.seen("b"));
        assert!(!d.seen("c"));
        assert!(!d.seen("a"));
    }

    /// 路由写入前到达的事件：路由就绪后重放一次，重复投递仍被去重。
    #[tokio::test]
    async fn events_before_route_are_replayed_once() {
        let (etx, erx) = mpsc::unbounded_channel();
        let (otx, mut orx) = mpsc::unbounded_channel();
        let routes: Arc<Mutex<HashMap<String, Route>>> = Default::default();
        let changed = Arc::new(tokio::sync::Notify::new());
        tokio::spawn(consume_events(erx, routes.clone(), changed.clone(), otx, 16));
        let raw = RawEvent {
            event_id: "e1".into(),
            event_type: "k".into(),
            subscribe_id: "s1".into(),
            data: "{}".into(),
            ..Default::default()
        };
        etx.send(raw.clone()).unwrap();
        etx.send(raw).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(orx.try_recv().is_err(), "路由就绪前不应投递");

        routes.lock().unwrap().insert(
            "s1".into(),
            Route {
                listener: 7,
                kind: "x".into(),
                event_key: "k".into(),
                flatten: false,
                include_voip_sdk_token: false,
            },
        );
        changed.notify_one();
        let ev = tokio::time::timeout(Duration::from_secs(1), orx.recv())
            .await
            .expect("应重放缓存的事件")
            .unwrap();
        assert!(matches!(ev, HubEvent::Record { listener: 7, .. }));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(orx.try_recv().is_err(), "重复事件应被去重");
    }
}
