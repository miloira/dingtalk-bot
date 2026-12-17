//! dws `ding` 产品：DING 消息列表、接收状态、以本人 / 企业机器人身份发送与撤回。
//!
//! 移植自 dws `internal/shortcut/ding/{ding,common}.go`（`ding +list` 等快捷命令）与
//! `internal/helpers/ding.go`（`ding message ...` 原子命令）。两边都有的命令合并成一个方法，
//! 按快捷命令的严格校验实现；方法注释里标了对应的 dws 命令。
//!
//! 写操作走 [`crate::DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::DtResult;
use crate::products::oa::common::{
    as_int, clean_list, done, fail, post_write, required, rerr, verr,
};

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `list_dings` 选项（`ding +list` / `ding message list`）。
#[derive(Debug, Clone, Default)]
pub struct DingListOptions {
    /// 分页游标，首次不传或传 0；不能小于 0
    pub cursor: Option<i64>,
    /// DING 类型：ALL（默认）、UNREAD、SEND、NEW_COMMENT、DELETED
    pub ding_type: Option<String>,
}

/// `send_ding` 选项（`ding +send-personal` / `ding message send-personal`）。
#[derive(Debug, Clone, Default)]
pub struct DingSendPersonalOptions {
    /// 接收人 openDingTalkId 列表（必填）
    pub users: Vec<String>,
    /// DING 内容（必填）
    pub content: String,
    /// 提醒方式：app（默认）/ sms / call（短信、电话有成本）
    pub remind_type: Option<String>,
    /// 幂等键（可选，不传由服务端生成）
    pub uuid: Option<String>,
}

/// `send_ding_by_message` 选项（`ding message send-by-message`）。
#[derive(Debug, Clone, Default)]
pub struct DingSendByMessageOptions {
    /// 原消息所在会话 openConversationId（必填）
    pub conversation_id: String,
    /// 原消息 openMessageId（必填）
    pub message_id: String,
    /// 接收人 openDingTalkId 列表（必填）
    pub users: Vec<String>,
    /// 提醒方式：app（默认）/ sms / call
    pub remind_type: Option<String>,
    /// 幂等键（可选）
    pub uuid: Option<String>,
}

/// `send_robot_ding` 选项（`ding message send`）。
#[derive(Debug, Clone, Default)]
pub struct DingRobotSendOptions {
    /// 机器人编码；不传时读环境变量 `DINGTALK_DING_ROBOT_CODE`
    pub robot_code: Option<String>,
    /// 接收人 userId 列表（必填）
    pub users: Vec<String>,
    /// 消息内容（必填）
    pub content: String,
    /// 提醒方式：app（默认，未知值也按 app）/ sms / call
    pub remind_type: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 工具函数                                                            */
/* ------------------------------------------------------------------ */

/// dws `dingPersonalRemindType`：app→APP、sms→SMS、call→PHONE。
fn personal_remind_type(v: Option<&str>) -> DtResult<&'static str> {
    match v.unwrap_or("app").trim().to_lowercase().as_str() {
        "app" => Ok("APP"),
        "sms" => Ok("SMS"),
        "call" => Ok("PHONE"),
        _ => Err(verr("--type 必须是 app、sms 或 call")),
    }
}

/// dws `resolveDingRobotCode`：显式值 → `DINGTALK_DING_ROBOT_CODE`。
fn robot_code(explicit: Option<&str>) -> DtResult<String> {
    let mut code = explicit.unwrap_or_default().trim().to_string();
    if code.is_empty() {
        code = std::env::var("DINGTALK_DING_ROBOT_CODE")
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    if code.is_empty() {
        return Err(verr(
            "缺少企业机器人凭据：请提供当前组织内有效且已发布机器人的 robot_code（或设置 DINGTALK_DING_ROBOT_CODE）",
        ));
    }
    Ok(code)
}

const LIST_OP: &str = "im/list_ding_messages";

/// dws `dingRequireResult`：success 必须是 true，result 必须是对象。
fn require_result<'a>(data: &'a Value, op: &str) -> DtResult<&'a Map<String, Value>> {
    let m = data.as_object().filter(|m| !m.is_empty()).ok_or_else(|| {
        rerr(
            "empty_tool_response",
            format!("{op}: 服务返回空响应，无法证明 DING 调用成功或结果确实为空"),
        )
    })?;
    match m.get("success") {
        None => return Err(rerr("missing_success", "DING 响应缺少 success 业务状态")),
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            let msg = ["errorMsg", "errorMessage", "message"]
                .iter()
                .find_map(|k| {
                    m.get(*k)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("DING 服务明确返回失败");
            return Err(rerr("remote_failure", msg));
        }
        Some(_) => return Err(rerr("invalid_success_type", "DING 响应 success 应为布尔值")),
    }
    m.get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| rerr("missing_result", "DING 成功响应缺少 result 对象"))
}

fn require_items<'a>(
    result: &'a Map<String, Value>,
    field: &str,
) -> DtResult<Vec<&'a Map<String, Value>>> {
    let raw = result.get(field).ok_or_else(|| {
        rerr(
            "missing_collection",
            format!("DING 成功响应缺少 result.{field} 数组"),
        )
    })?;
    let arr = raw.as_array().ok_or_else(|| {
        rerr(
            "malformed_collection",
            format!("DING result.{field} 应为数组"),
        )
    })?;
    arr.iter()
        .enumerate()
        .map(|(i, v)| {
            v.as_object().filter(|m| !m.is_empty()).ok_or_else(|| {
                rerr(
                    "malformed_item",
                    format!("DING result.{field}[{i}] 不是非空对象"),
                )
            })
        })
        .collect()
}

fn required_str(item: &Map<String, Value>, field: &str, i: usize) -> DtResult<String> {
    match item.get(field).and_then(Value::as_str).map(str::trim) {
        Some(s) if !s.is_empty() => Ok(s.to_string()),
        _ => Err(rerr(
            "missing_item_identity",
            format!("DING 结果第 {i} 项缺少非空 {field}"),
        )),
    }
}

/// dws `dingProjectMessages`：返回 (messages, hasMore, nextCursor)。
fn project_messages(data: &Value) -> DtResult<(Vec<Value>, bool, Option<i64>)> {
    let result = require_result(data, LIST_OP)?;
    let items = require_items(result, "dingMessages")?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = required_str(item, "openDingId", i)?;
        if !seen.insert(id.clone()) {
            return Err(rerr(
                "duplicate_item_identity",
                "当前 DING 页包含重复 openDingId",
            ));
        }
        let mut p = Map::new();
        p.insert("openDingId".into(), json!(id));
        for (src, dst) in [
            ("dingContent", "content"),
            ("dingSourceOpenMessageId", "sourceMessageId"),
            ("sendTime", "sendTime"),
            ("senderNick", "senderNick"),
        ] {
            match item.get(src) {
                None | Some(Value::Null) => {}
                Some(Value::String(s)) => {
                    if !s.trim().is_empty() {
                        p.insert(dst.into(), json!(s.trim()));
                    }
                }
                Some(_) => {
                    return Err(rerr(
                        "malformed_item",
                        format!("DING 结果第 {i} 项字段 {src} 应为字符串"),
                    ))
                }
            }
        }
        out.push(Value::Object(p));
    }
    let has_more = match result.get("hasMore") {
        None => {
            return Err(rerr(
                "missing_pagination",
                "DING 列表缺少 result.hasMore，不能宣称当前页完整",
            ))
        }
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(rerr(
                "malformed_pagination",
                "DING result.hasMore 应为布尔值",
            ))
        }
    };
    if !has_more {
        if let Some(n) = result.get("nextCursor").filter(|v| !v.is_null()) {
            if as_int(n) != Some(0) {
                return Err(rerr(
                    "conflicting_pagination",
                    "hasMore=false 但 nextCursor 仍表示后续页",
                ));
            }
        }
        return Ok((out, false, None));
    }
    if out.is_empty() {
        return Err(rerr(
            "empty_page_with_continuation",
            "DING 空页仍声明 hasMore=true，无法证明游标可安全推进",
        ));
    }
    match result.get("nextCursor").and_then(as_int) {
        Some(n) if n > 0 => Ok((out, true, Some(n))),
        _ => Err(rerr(
            "missing_next_cursor",
            "hasMore=true 时必须返回正整数 nextCursor",
        )),
    }
}

/// dws `dingProjectReceivers`。
fn project_receivers(data: &Value, expected: &str) -> DtResult<Vec<Value>> {
    let result = require_result(data, "im/list_ding_receiver_status")?;
    let items = require_items(result, "receivers")?;
    if items.is_empty() {
        return Err(rerr(
            "empty_receiver_status",
            "DING 接收状态显式为空，无法证明目标 DING 的接收状态",
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = required_str(item, "openDingId", i)?;
        if id != expected {
            return Err(rerr(
                "identity_mismatch",
                "DING 接收状态的 openDingId 与请求目标不一致",
            ));
        }
        let status = item
            .get("confirmedStatus")
            .and_then(as_int)
            .ok_or_else(|| {
                rerr(
                    "malformed_item",
                    format!("DING 接收状态第 {i} 项 confirmedStatus 不是整数"),
                )
            })?;
        let nick = required_str(item, "receiverNick", i)?;
        out.push(json!({ "openDingId": id, "confirmedStatus": status, "receiverNick": nick }));
    }
    Ok(out)
}

/// dws `enrichDingConversionReceipt`：校验消息转 DING 的回执并补充撤回目标。
fn conversion_receipt(data: &Value, conversation_id: &str, message_id: &str) -> DtResult<Value> {
    let mut env = data.as_object().cloned().ok_or_else(|| {
        rerr(
            "malformed_conversion_receipt",
            "消息转 DING 返回了无法验证的响应",
        )
    })?;
    if env.get("success") != Some(&Value::Bool(true)) {
        let msg = ["errorMsg", "errorMessage", "message"]
            .iter()
            .find_map(|k| {
                env.get(*k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("消息转 DING 未返回明确成功状态")
            .to_string();
        return Err(rerr("conversion_failed", msg));
    }
    let mut result = env
        .get("result")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| {
            rerr(
                "missing_conversion_receipt",
                "消息转 DING 成功响应缺少 result 对象",
            )
        })?;
    let id = result
        .get("openDingId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            rerr(
                "missing_ding_identity",
                "消息转 DING 成功响应缺少 openDingId，不能安全执行后续撤回",
            )
        })?;
    result.insert("openDingId".into(), json!(id));
    result.insert("resourceType".into(), json!("ding"));
    result.insert("sourceMessageId".into(), json!(message_id.trim()));
    result.insert("sourceConversationId".into(), json!(conversation_id.trim()));
    result.insert(
        "recallTarget".into(),
        json!({ "resourceType": "ding", "openDingId": id }),
    );
    env.insert("result".into(), Value::Object(result));
    Ok(Value::Object(env))
}

impl crate::products::DingApi<'_> {
    /// 查询 DING 消息列表（dws `ding +list`，兼容 `ding message list`）→ `im/list_ding_messages`。
    ///
    /// 严格校验：`success=true`、`result.dingMessages` 数组、稳定且不重复的 openDingId、
    /// `hasMore` 与正整数 `nextCursor`；续页游标与当前游标相同时报错（游标停滞）。
    /// 返回 `{count, messages[{openDingId, content, sourceMessageId, sendTime, senderNick}], complete, nextCursor?}`。
    pub async fn list_dings(&self, o: DingListOptions) -> ApiResult {
        if o.cursor.is_some_and(|c| c < 0) {
            return ApiResult::invalid("--cursor 不能小于 0");
        }
        let ty = o
            .ding_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("ALL");
        let mut args = json!({ "type": ty });
        if let Some(c) = o.cursor {
            args["cursor"] = json!(c);
        }
        let r = self.read("im", "list_ding_messages", args).await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        let (messages, has_more, next) = match project_messages(&data) {
            Ok(v) => v,
            Err(e) => return fail("im", "list_ding_messages", e),
        };
        if has_more && next == Some(o.cursor.unwrap_or(0)) {
            return fail(
                "im",
                "list_ding_messages",
                rerr("stalled_cursor", "nextCursor 与当前游标相同，续页停滞"),
            );
        }
        let mut p = Map::new();
        p.insert("count".into(), json!(messages.len()));
        p.insert("messages".into(), Value::Array(messages));
        p.insert("complete".into(), json!(!has_more));
        if let (true, Some(n)) = (has_more, next) {
            p.insert("nextCursor".into(), json!(n.to_string()));
        }
        done("im", "list_ding_messages", Value::Object(p))
    }

    /// 查询 DING 接收人已读状态（dws `ding +receiver-status`，兼容 `ding message receiver-status`）
    /// → `im/list_ding_receiver_status`。
    ///
    /// 严格校验每条接收状态的 openDingId 与请求一致、`confirmedStatus` 为整数、`receiverNick` 非空；
    /// 空列表视为失败。返回 `{count, receivers[{openDingId, confirmedStatus, receiverNick}]}`。
    pub async fn get_receiver_status(&self, open_ding_id: &str) -> ApiResult {
        let id = match required(open_ding_id, "ding-id") {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let r = self
            .read(
                "im",
                "list_ding_receiver_status",
                json!({ "openDingId": id }),
            )
            .await;
        if !r.ok {
            return r;
        }
        match project_receivers(r.data.as_ref().unwrap_or(&Value::Null), &id) {
            Ok(rows) => done(
                "im",
                "list_ding_receiver_status",
                json!({ "count": rows.len(), "receivers": rows }),
            ),
            Err(e) => fail("im", "list_ding_receiver_status", e),
        }
    }

    /// 以本人身份发送 DING（dws `ding +send-personal` / `ding message send-personal`）
    /// → `im/send_personal_ding`。写操作；短信 / 电话有成本。
    pub async fn send_ding(&self, o: DingSendPersonalOptions) -> ApiResult {
        let users = clean_list(&o.users);
        let args = (|| {
            if users.is_empty() {
                return Err(verr("--users 不能为空"));
            }
            if o.content.trim().is_empty() {
                return Err(verr("--content 不能为空"));
            }
            let remind = personal_remind_type(o.remind_type.as_deref())?;
            let mut a = json!({
                "receiverOpenDingTalkIds": users,
                "content": o.content,
                "remindType": remind,
            });
            if let Some(u) = o.uuid.as_deref().filter(|s| !s.is_empty()) {
                a["uuid"] = json!(u);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("ding.send_personal")
                .to(json!({ "users": users }))
                .input(&o.content),
            "im",
            "send_personal_ding",
            args,
        )
        .await
    }

    /// 把一条聊天消息转成 DING（dws `ding message send-by-message` → `im/send_ding_by_message`）。写操作。
    ///
    /// dws 的快捷命令 `ding +send-by-message` 在能力闸门处直接拒绝执行（下游缺少稳定接收人身份和
    /// 可查询的撤回终态）；这里移植的是仍可执行的原子命令。成功回执必须有 `success=true` 和
    /// `result.openDingId`，并补充 `resourceType` / `sourceMessageId` / `sourceConversationId` / `recallTarget`。
    pub async fn send_ding_by_message(&self, o: DingSendByMessageOptions) -> ApiResult {
        let users = clean_list(&o.users);
        let args = (|| {
            let cid = required(&o.conversation_id, "group")?;
            let mid = required(&o.message_id, "message-id")?;
            if users.is_empty() {
                return Err(verr("--users 不能为空"));
            }
            let remind = personal_remind_type(o.remind_type.as_deref())?;
            let mut a = json!({
                "openConversationId": cid,
                "openMessageId": mid,
                "receiverOpenDingTalkIds": users,
                "remindType": remind,
            });
            if let Some(u) = o.uuid.as_deref().filter(|s| !s.is_empty()) {
                a["uuid"] = json!(u);
            }
            Ok(a)
        })();
        let r = self
            .write(
                WriteMeta::new("ding.send_by_message").to(json!({
                    "openConversationId": o.conversation_id, "openMessageId": o.message_id, "users": users
                })),
                "im",
                "send_ding_by_message",
                args,
            )
            .await;
        post_write(r, |d| {
            conversion_receipt(d, &o.conversation_id, &o.message_id)
        })
    }

    /// 撤回本人发起的 DING（dws `ding +recall-personal` / `ding message recall-personal`）
    /// → `im/recall_personal_ding`。高风险写操作；openDingId 是不透明标识，原样传给服务端。
    pub async fn recall_ding(&self, open_ding_id: &str) -> ApiResult {
        let args = if open_ding_id.trim().is_empty() {
            Err(verr("openDingId 不能为空"))
        } else {
            Ok(json!({ "openDingId": open_ding_id }))
        };
        self.write(
            WriteMeta::new("ding.recall_personal").to(json!({ "openDingId": open_ding_id })),
            "im",
            "recall_personal_ding",
            args,
        )
        .await
    }

    /// 以企业机器人发送应用内 / 短信 / 电话 DING（dws `ding message send` → `ding/send_ding_message`）。写操作。
    ///
    /// `remindType`：app=1、sms=2、call=3，未知值按 1（与 dws 一致）。
    pub async fn send_robot_ding(&self, o: DingRobotSendOptions) -> ApiResult {
        let users = clean_list(&o.users);
        let args = (|| {
            if users.is_empty() {
                return Err(verr("--users 不能为空"));
            }
            if o.content.is_empty() {
                return Err(verr("--content 不能为空"));
            }
            let code = robot_code(o.robot_code.as_deref())?;
            let remind = match o.remind_type.as_deref().unwrap_or("app") {
                "sms" => 2,
                "call" => 3,
                _ => 1,
            };
            Ok(json!({
                "robotCode": code,
                "remindType": remind,
                "receiverUserIdList": users,
                "content": o.content,
            }))
        })();
        self.write(
            WriteMeta::new("ding.robot_send")
                .to(json!({ "users": users }))
                .input(&o.content),
            "ding",
            "send_ding_message",
            args,
        )
        .await
    }

    /// 撤回机器人 DING（dws `ding message recall` → `ding/recall_ding_message`）。写操作。
    pub async fn recall_robot_ding(
        &self,
        robot_code_opt: Option<&str>,
        open_ding_id: &str,
    ) -> ApiResult {
        let args = (|| {
            if open_ding_id.trim().is_empty() {
                return Err(verr("openDingId 不能为空"));
            }
            let code = robot_code(robot_code_opt)?;
            Ok(json!({ "robotCode": code, "openDingId": open_ding_id }))
        })();
        self.write(
            WriteMeta::new("ding.robot_recall").to(json!({ "openDingId": open_ding_id })),
            "ding",
            "recall_ding_message",
            args,
        )
        .await
    }
}
