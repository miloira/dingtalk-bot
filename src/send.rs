//! 发送扩展：送达确认 / 回执、本地文件、机器人媒体、话题与单聊引用回复、资源下载、流式卡片。
//!
//! 移植自 dws `internal/shortcut/chat/{unified_send,send_extensions,reply_extensions,
//! resource_download,chat_message}.go`、`internal/shortcut/chatmsg/{send_status,card_ref,card_update}.go`、
//! `internal/helpers/chat_delivery.go`。

use crate::types::{FileMessageType, ResourceType};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, BotContent, BotTarget, Client, FileOptions, SendParams, Target, WriteMeta};
use crate::dingtalk::chat::{self, ResolvedTarget};
use crate::dingtalk::chatmsg;
use crate::dingtalk::files::{self, UploadTarget};
use crate::dingtalk::{resolver, DtError, DtResult};

pub(crate) fn group_of(t: &ResolvedTarget) -> Option<String> {
    match t {
        ResolvedTarget::Group(g) => Some(g.clone()),
        _ => None,
    }
}

/// 递归找第一个非空字符串（`result|data|response|content|message` 包装内）。
fn find_send_string(v: &Value, keys: &[&str], depth: u8) -> Option<String> {
    if depth > 8 {
        return None;
    }
    match v {
        Value::Object(m) => {
            for k in keys {
                if let Some(s) = m
                    .get(*k)
                    .map(chatmsg::scalar_string)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s);
                }
            }
            ["result", "data", "response", "content", "message"]
                .iter()
                .find_map(|k| m.get(*k).and_then(|c| find_send_string(c, keys, depth + 1)))
        }
        Value::Array(a) => a.iter().find_map(|c| find_send_string(c, keys, depth + 1)),
        _ => None,
    }
}

/// 发送回执（dws `ProjectMessageSendReceipt`）。
pub fn send_receipt(data: &Value) -> Value {
    let task = find_send_string(data, &["openTaskId", "taskId"], 0).unwrap_or_default();
    let mid = find_send_string(data, &["openMessageId", "messageId", "msgId"], 0);
    let cid = find_send_string(
        data,
        &["openConversationId", "conversationId", "openCid"],
        0,
    );
    let ready = mid.is_some() && cid.is_some();
    let mut r = json!({
        "contractVersion": "im.message-send-receipt.v1",
        "openTaskId": task,
        "readyForMessageActions": ready,
    });
    if mid.is_some() || cid.is_some() {
        r["messageRef"] = json!({ "openMessageId": mid, "openConversationId": cid });
    }
    if !ready && task.is_empty() {
        r["capabilityGap"] = json!(
            "服务端没有返回 openMessageId / openConversationId 或 openTaskId，无法追踪这条消息"
        );
    }
    r
}

/// 卡片响应里找字符串（直接键 → result/data/card/response → 其余键按字母序）。
fn find_card_string(v: &Value, keys: &[&str], depth: u8) -> Option<String> {
    if depth > 12 {
        return None;
    }
    match v {
        Value::Object(m) => {
            for k in keys {
                if let Some(Value::String(s)) = m.get(*k) {
                    if !s.trim().is_empty() {
                        return Some(s.clone());
                    }
                }
            }
            for k in ["result", "data", "card", "response"] {
                if let Some(s) = m.get(k).and_then(|c| find_card_string(c, keys, depth + 1)) {
                    return Some(s);
                }
            }
            let mut rest: Vec<&String> = m
                .keys()
                .filter(|k| !["result", "data", "card", "response"].contains(&k.as_str()))
                .collect();
            rest.sort();
            rest.into_iter()
                .find_map(|k| find_card_string(&m[k], keys, depth + 1))
        }
        Value::Array(a) => a.iter().find_map(|c| find_card_string(c, keys, depth + 1)),
        Value::String(s) => {
            let t = s.trim();
            if t.starts_with('{') || t.starts_with('[') {
                serde_json::from_str::<Value>(t)
                    .ok()
                    .and_then(|x| find_card_string(&x, keys, depth + 1))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// 卡片更新结果校验（dws `VerifyStreamingCardUpdate`）：Ok((verified, evidence))。
pub fn verify_card_update(biz_id: &str, resp: &Value) -> DtResult<(bool, String)> {
    let mut accepted: Option<String> = None;
    let mut positive: Option<String> = None;
    let mut negative: Option<String> = None;
    fn walk(
        v: &Value,
        biz: &str,
        acc: &mut Option<String>,
        pos: &mut Option<String>,
        neg: &mut Option<String>,
        depth: u8,
    ) -> DtResult<()> {
        if depth > 8 {
            return Ok(());
        }
        match v {
            Value::Bool(b) => {
                let e = format!("result={b}");
                if *b {
                    pos.get_or_insert(e)
                } else {
                    neg.get_or_insert(e)
                };
            }
            Value::Array(a) => {
                for x in a {
                    walk(x, biz, acc, pos, neg, depth + 1)?;
                }
            }
            Value::Object(m) => {
                if m.get("success") == Some(&Value::Bool(true)) {
                    acc.get_or_insert("success=true".into());
                }
                if m.get("success") == Some(&Value::Bool(false)) {
                    neg.get_or_insert("success=false".into());
                }
                for k in ["bizId", "bizID", "biz_id"] {
                    if let Some(s) = m.get(k).and_then(Value::as_str) {
                        if !s.trim().is_empty() && s.trim() != biz {
                            return Err(DtError::api("卡片更新返回的 bizId 与请求不一致"));
                        }
                    }
                }
                for k in ["updated", "applied"] {
                    if let Some(b) = m.get(k).and_then(Value::as_bool) {
                        let e = format!("{k}={b}");
                        if b {
                            pos.get_or_insert(e)
                        } else {
                            neg.get_or_insert(e)
                        };
                    }
                }
                for k in ["affectedCount", "updatedCount", "modifiedCount"] {
                    if let Some(n) = m.get(k).and_then(Value::as_i64) {
                        let e = format!("{k}={n}");
                        if n > 0 {
                            pos.get_or_insert(e)
                        } else {
                            neg.get_or_insert(e)
                        };
                    }
                }
                if m.get("errorCode").is_some_and(|e| !e.is_null() && e != "") {
                    neg.get_or_insert("errorCode=non-empty".into());
                }
                for k in ["result", "data", "response", "card"] {
                    if let Some(c) = m.get(k) {
                        if c.is_object() || c.is_array() || c.is_boolean() {
                            walk(c, biz, acc, pos, neg, depth + 1)?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(resp, biz_id, &mut accepted, &mut positive, &mut negative, 0)?;
    match (positive, negative, accepted) {
        (Some(_), Some(n), _) | (None, Some(n), Some(_)) => {
            Err(DtError::api(format!("卡片更新结果互相矛盾（{n}），不可信")))
        }
        (Some(p), None, _) => Ok((true, p)),
        (None, Some(n), None) => Err(DtError::api(format!("卡片更新未生效（{n}）"))),
        (None, None, Some(a)) => Ok((false, a)),
        (None, None, None) => Err(DtError::api("卡片更新结果无法确认")),
    }
}

/// `resource_download` 选项（对应 `chat +messages-resource-download`）。
#[derive(Debug, Clone, Default)]
pub struct DownloadResourceOptions {
    /// 资源所属消息（mediaId 必填；fileId 可省略）
    pub message_id: Option<String>,
    pub conversation_id: Option<String>,
    /// 资源 ID 的类型，默认 `MediaId`
    pub resource_type: Option<ResourceType>,
    /// 输出路径，工作目录内的相对路径（默认 .）
    pub output: Option<String>,
    pub overwrite: bool,
    /// 分段下载每段字节数（0 = 整文件；4096-33554432）
    pub part_size: Option<u64>,
    /// 分段失败重试次数 0-3（默认 2）
    pub retries: Option<u32>,
    /// 重试间隔毫秒 0-10000（默认 200）
    pub retry_delay_ms: Option<u64>,
}

/// `send_stream_card` 选项（对应 `chat +messages-send-card`）。
#[derive(Debug, Clone, Default)]
pub struct StreamCardOptions {
    /// 创建后立即写入的正文；省略只创建并返回 bizId
    pub content: Option<String>,
    /// 1 处理中 / 2 输入中 / 3 完成（默认）/ 4 执行中 / 5 错误；需同时给 content
    pub flow_status: Option<u8>,
    /// 仅群聊
    pub at_open_dingtalk_ids: Vec<String>,
    /// 仅群聊
    pub at_all: bool,
}

impl Client {
    /// 发送后处理：附加回执；`wait` 时轮询送达状态。
    pub(crate) async fn after_send(
        &self,
        mut r: ApiResult,
        wait: bool,
        group: Option<String>,
        key: Option<String>,
    ) -> ApiResult {
        if !r.ok || r.dry_run || r.already_sent {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        let receipt = send_receipt(&data);
        if !wait {
            if let Some(Value::Object(m)) = r.data.as_mut() {
                m.insert("sendReceipt".into(), receipt);
            }
            return r;
        }
        let mid_keys = ["openMessageId", "openMsgId", "messageId", "msgId"];
        let mut mid = find_send_string(&data, &mid_keys, 0);
        let mut status = "unknown".to_string();
        let mut cid = group.or_else(|| {
            find_send_string(
                &data,
                &["conversationId", "openConversationId", "openConvThreadId"],
                0,
            )
        });
        if mid.is_some() {
            status = "delivered".into();
        } else if let Some(task) = find_send_string(&data, &["openTaskId", "taskId"], 0) {
            let deadline = Instant::now() + Duration::from_secs(2);
            for attempt in 0..8 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                if Instant::now() > deadline {
                    break;
                }
                match self
                    .caller()
                    .call(
                        "im",
                        "query_message_send_status",
                        json!({ "openTaskId": task }),
                    )
                    .await
                {
                    Ok(v) => {
                        if let Some(m) = find_send_string(&v, &mid_keys, 0) {
                            mid = Some(m);
                            let st = find_send_string(
                                &v,
                                &["deliveryStatus", "sendStatus", "status"],
                                0,
                            )
                            .unwrap_or_default()
                            .to_lowercase();
                            status = if ["delivered", "success", "accepted"].contains(&st.as_str())
                                || st.is_empty()
                            {
                                "delivered".into()
                            } else {
                                st
                            };
                            if cid.is_none() {
                                cid = find_send_string(
                                    &v,
                                    &["conversationId", "openConversationId", "openConvThreadId"],
                                    0,
                                );
                            }
                            break;
                        }
                    }
                    Err(e)
                        if e.code.as_deref() == Some("1001")
                            || e.message.contains("消息不存在") =>
                    {
                        continue
                    }
                    Err(e) => {
                        r.error = Some(format!("消息已发出，但查询送达状态失败：{e}"));
                        break;
                    }
                }
            }
        }
        if mid.is_none() && r.error.is_none() {
            r.error = Some("消息已发出，但 2 秒内未确认送达（delivery_unknown）；不要重发".into());
        }
        r.data = Some(json!({
            "conversationId": cid,
            "deliveryStatus": status,
            "idempotencyKey": key,
            "openMessageId": mid,
            "sendReceipt": receipt,
            "result": data,
        }));
        r
    }

    /// 发送工作目录内的本地文件（dws `--file`：init → 上传 → commit → `send_personal_message`）。
    /// `msg_type` 可为 file / audio / video，服务端都按文件消息展示。
    pub async fn send_file(&self, to: &Target, file_path: &str, opts: FileOptions) -> ApiResult {
        let opts = SendParams::from(opts);
        let o = self.msg_opts(&opts);
        let meta = WriteMeta::new("sendFile").to(to.to_json()).input(file_path);
        let prep = async {
            if let Some(t) = opts.msg_type.map(FileMessageType::as_str) {
                if !["file", "audio", "video"].contains(&t) {
                    return Err(DtError::validation("msg_type 只支持 file / audio / video"));
                }
            }
            if !opts.at_open_dingtalk_ids.is_empty() || opts.at_all {
                return Err(DtError::validation("文件消息不支持 @"));
            }
            let t = chat::resolve_target(self.caller(), to).await?;
            let abs = files::safe_input_path(&self.options().cwd, file_path)?;
            let f = files::local_file_meta(&abs)?;
            Ok((t, f))
        }
        .await;
        let (t, f) = match prep {
            Ok(x) => x,
            Err(e) => {
                return self
                    .write(meta, "chat", "send_personal_message", Err(e))
                    .await
            }
        };
        let upload = match &t {
            ResolvedTarget::Group(g) => UploadTarget::Conversation(g.clone()),
            ResolvedTarget::OpenDingTalkId(i) => UploadTarget::OpenDingTalkId(i.clone()),
            ResolvedTarget::UserId(u) => UploadTarget::UserId(u.clone()),
        };
        if self.options().dry_run {
            let mut a = Map::new();
            a.insert("msgType".into(), json!("file"));
            a.insert(
                "file".into(),
                json!({ "path": file_path, "name": f.name, "sizeBytes": f.size }),
            );
            t.apply(&mut a);
            return self
                .write(meta, "chat", "send_personal_message", Ok(Value::Object(a)))
                .await;
        }
        let args = async {
            let commit = tokio::time::timeout(
                Duration::from_secs(600),
                files::upload_conversation_file(
                    self.caller(),
                    &upload,
                    &f,
                    o.uuid.as_deref(),
                    files::FILE_PUT_TIMEOUT.max(self.options().timeout),
                ),
            )
            .await
            .map_err(|_| DtError::network("文件上传超时（10 分钟）"))??;
            let (d, s) = files::parse_dentry_space(&commit)?;
            let mut a = Map::new();
            a.insert("msgType".into(), json!("file"));
            a.insert("content".into(), json!(files::file_content(&f, d, s)));
            if o.ai_tag {
                a.insert("clawType".into(), json!(crate::dingtalk::mcp::claw_type()));
            }
            t.apply(&mut a);
            if let Some(k) = &o.uuid {
                a.insert("uuid".into(), json!(k));
            }
            Ok(Value::Object(a))
        }
        .await;
        let mut r = self
            .write(meta, "chat", "send_personal_message", args)
            .await;
        if r.ok {
            let data = r.data.clone().unwrap_or(Value::Null);
            r.data = Some(json!({
                "requestedMessageType": opts.msg_type.map(FileMessageType::as_str).unwrap_or("file"),
                "effectiveMessageType": "file",
                "file": { "path": file_path, "name": f.name, "sizeBytes": f.size },
                "result": data,
                "sendReceipt": send_receipt(&data),
            }));
        }
        r
    }

    /// 机器人发图片（URL）/ 本地文件。
    pub(crate) async fn send_bot_media(
        &self,
        robot_code: &str,
        to: &BotTarget,
        content: BotContent,
    ) -> ApiResult {
        let mut groups: Vec<String> = to.group.iter().cloned().collect();
        for g in &to.groups {
            if !groups.contains(g) {
                groups.push(g.clone());
            }
        }
        let meta =
            || WriteMeta::new("sendAsBot").to(json!({ "groups": groups, "userIds": to.user_ids }));
        let check = || -> DtResult<()> {
            if robot_code.trim().is_empty() {
                return Err(DtError::validation("robot_code 不能为空"));
            }
            if !to.open_dingtalk_ids.is_empty() {
                return Err(DtError::validation("机器人媒体单聊请用 user_ids"));
            }
            if !groups.is_empty() && !to.user_ids.is_empty() {
                return Err(DtError::validation("群和单聊接收者不能同时指定"));
            }
            if groups.is_empty() && to.user_ids.is_empty() {
                return Err(DtError::validation("没有发送目标"));
            }
            if groups.len() > 100 {
                return Err(DtError::validation("最多 100 个群"));
            }
            Ok(())
        };
        if let Err(e) = check() {
            return self
                .write(meta(), "bot", "send_robot_group_message", Err(e))
                .await;
        }
        let (key, field, value) = match &content {
            BotContent::ImageUrl(u) => {
                let ok = url::Url::parse(u).ok().is_some_and(|x| {
                    matches!(x.scheme(), "http" | "https")
                        && x.host_str().is_some_and(|h| !h.is_empty())
                        && x.username().is_empty()
                        && x.password().is_none()
                });
                if !ok {
                    return self
                        .write(
                            meta(),
                            "bot",
                            "send_robot_group_message",
                            Err(DtError::validation(
                                "image_url 必须是不含凭据的 http(s) 地址",
                            )),
                        )
                        .await;
                }
                ("sampleImageMsg", "photoURL", u.clone())
            }
            BotContent::File(path) => {
                if groups.len() + to.user_ids.len() != 1 {
                    return self
                        .write(
                            meta(),
                            "bot",
                            "send_robot_group_message",
                            Err(DtError::validation(
                                "机器人本地文件必须且只能发给一个群或一个人",
                            )),
                        )
                        .await;
                }
                let target = match groups.first() {
                    Some(g) => UploadTarget::Conversation(g.clone()),
                    None => UploadTarget::UserId(to.user_ids[0].clone()),
                };
                let link = async {
                    let abs = files::safe_input_path(&self.options().cwd, path)?;
                    let f = files::local_file_meta(&abs)?;
                    if self.options().dry_run {
                        return Ok(format!("<upload {}>", f.name));
                    }
                    let commit = files::upload_conversation_file(
                        self.caller(),
                        &target,
                        &f,
                        None,
                        files::FILE_PUT_TIMEOUT,
                    )
                    .await?;
                    files::parse_download_url(&commit)
                }
                .await;
                match link {
                    Ok(l) => ("sampleDingtalkDriveFile", "fileUrl", l),
                    Err(e) => {
                        return self
                            .write(meta(), "bot", "send_robot_group_message", Err(e))
                            .await
                    }
                }
            }
            _ => unreachable!(),
        };
        if groups.is_empty() {
            let args = json!({ "robotCode": robot_code, "msgType": key, field: value, "userIds": to.user_ids });
            return self
                .write(meta(), "bot", "batch_send_robot_msg_to_users", Ok(args))
                .await;
        }
        // 发往不同的群、互不依赖：有界并发（最多 4 个在途），结果按群的原顺序汇总
        let results: Vec<Value> = futures_util::StreamExt::collect(futures_util::StreamExt::buffered(
            futures_util::stream::iter(groups.iter().map(|g| {
                let args = json!({ "robotCode": robot_code, "msgKey": key, field: value.clone(), "openConversationId": g });
                let meta = meta();
                async move {
                    let r = self
                        .write(meta, "bot", "send_robot_group_message", Ok(args))
                        .await;
                    json!({ "target": g, "ok": r.ok, "error": r.error, "result": r.data })
                }
            })),
            4,
        ))
        .await;
        if results.len() == 1 {
            let ok = results[0]["ok"] == true;
            return ApiResult {
                ok,
                error: results[0]["error"].as_str().map(str::to_string),
                data: results[0].get("result").cloned(),
                dry_run: self.options().dry_run,
                tool: Some("bot/send_robot_group_message".into()),
                ..Default::default()
            };
        }
        let failed = results.iter().filter(|r| r["ok"] != true).count();
        ApiResult {
            ok: failed == 0,
            error: (failed > 0).then(|| format!("{failed} 个群发送失败")),
            data: Some(
                json!({ "contractVersion": "im.batch-write.v1", "requestedCount": results.len(),
                "succeededCount": results.len() - failed, "failedCount": failed, "partial": failed > 0 && failed < results.len(), "results": results }),
            ),
            dry_run: self.options().dry_run,
            tool: Some("bot/send_robot_group_message".into()),
            ..Default::default()
        }
    }

    /// 话题内回复（dws `+messages-reply --reply-in-thread [--create-thread]`）。
    pub(crate) async fn reply_in_thread(
        &self,
        message_id: &str,
        text: &str,
        opts: SendParams,
    ) -> ApiResult {
        let o = self.msg_opts(&opts);
        let meta = || {
            WriteMeta::new("replyInThread")
                .input(text)
                .to(json!({ "messageId": message_id }))
        };
        let prep = async {
            if opts.open_dingtalk_id.is_some() {
                return Err(DtError::validation("话题回复不能和单聊引用回复同时使用"));
            }
            if opts.create_thread && opts.thread_id.is_some() {
                return Err(DtError::validation(
                    "create_thread 不能和 thread_id 同时指定",
                ));
            }
            let m = chat::exact_message(self.caller(), opts.conversation_id.as_deref(), message_id)
                .await?;
            let cid = chat::conversation_id_of(&m);
            let thread = chatmsg::first_string(&m, &["openConvThreadId", "threadId", "topicId"]);
            Ok((cid, thread))
        }
        .await;
        let (cid, mut thread) = match prep {
            Ok(x) => x,
            Err(e) => {
                return self
                    .write(meta(), "chat", "send_personal_message", Err(e))
                    .await
            }
        };
        let mut promoted = false;
        if (thread.is_empty() || thread == cid) && opts.create_thread {
            let args = json!({ "openConversationId": cid, "openMessageId": message_id });
            let r = self
                .write(
                    WriteMeta::new("convertToThread").to(json!({ "messageId": message_id })),
                    "im",
                    "convert_message_to_thread",
                    Ok(args),
                )
                .await;
            if !r.ok {
                return r;
            }
            if r.dry_run {
                thread = "<new thread>".into();
            } else {
                thread = r
                    .data
                    .as_ref()
                    .and_then(|d| {
                        chatmsg::first(d, &["openConvThreadId"])
                            .or_else(|| {
                                d.get("result")
                                    .and_then(|x| chatmsg::first(x, &["openConvThreadId"]))
                            })
                            .or_else(|| {
                                d.get("data")
                                    .and_then(|x| chatmsg::first(x, &["openConvThreadId"]))
                            })
                    })
                    .map(chatmsg::scalar_string)
                    .unwrap_or_default();
                if thread.is_empty() || thread == cid {
                    return self
                        .write(
                            meta(),
                            "chat",
                            "send_personal_message",
                            Err(DtError::api("话题转换已请求但结果未知；不要重复转换")),
                        )
                        .await;
                }
                promoted = true;
            }
        }
        if thread.is_empty() || thread == cid {
            return self
                .write(
                    meta(),
                    "chat",
                    "send_personal_message",
                    Err(DtError::validation(
                        "源消息不在话题里；需要时设置 create_thread",
                    )),
                )
                .await;
        }
        if opts.thread_id.as_deref().is_some_and(|t| t != thread) {
            return self
                .write(
                    meta(),
                    "chat",
                    "send_personal_message",
                    Err(DtError::validation("thread_id 与源消息的话题不一致")),
                )
                .await;
        }
        let ids: Vec<String> = opts.at_open_dingtalk_ids.clone();
        let body = chat::prepare_reply_mentions(text, &ids, opts.at_all);
        let mut mo = o.clone();
        mo.title = Some(chat::default_title(&body));
        let args = chat::markdown_args(&ResolvedTarget::Group(thread.clone()), &body, &mo);
        let mut r = self
            .write(meta(), "chat", "send_personal_message", args)
            .await;
        if !r.ok && promoted {
            r.error = Some(format!(
                "话题已转换（threadId={thread}），但回复未确认成功：{}",
                r.error.unwrap_or_default()
            ));
        }
        if r.ok && !r.dry_run {
            let data = r.data.clone().unwrap_or(Value::Null);
            r.data = Some(
                json!({ "identity": "user", "mode": "thread", "conversationId": thread, "sourceMessageId": message_id,
                "threadPromoted": promoted, "result": data, "sendReceipt": send_receipt(&data) }),
            );
        }
        r
    }

    /// 单聊引用回复（dws `+messages-reply --open-dingtalk-id`）。
    pub(crate) async fn reply_direct(
        &self,
        message_id: &str,
        text: &str,
        opts: SendParams,
    ) -> ApiResult {
        let o = self.msg_opts(&opts);
        let d = opts
            .open_dingtalk_id
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        let meta = WriteMeta::new("reply")
            .input(text)
            .to(json!({ "messageId": message_id, "openDingTalkId": d }));
        let args = async {
            if !opts.at_open_dingtalk_ids.is_empty() || opts.at_all {
                return Err(DtError::validation("单聊引用回复不支持 @"));
            }
            // 两次只读查询互不依赖，同时发出；校验顺序和返回的错误与先后执行时一致
            let (m, info) = tokio::join!(
                chat::exact_message(self.caller(), None, message_id),
                self.caller().call("chat", "get_conversation_info", json!({ "openDingTalkId": d })),
            );
            let m = m?;
            let cid = chat::conversation_id_of(&m);
            let sender = chat::sender_open_id_of(&m);
            if sender.is_empty() {
                return Err(DtError::validation("源消息缺少发送者 openDingTalkId，未回复"));
            }
            let info = info?;
            let mut scope = &info;
            if let Some(r) = scope.get("result").filter(|v| v.is_object()) {
                scope = r;
            }
            if let Some(c) = scope.get("conversationInfo").filter(|v| v.is_object()) {
                scope = c;
            }
            let dm_cid = chatmsg::first_string(scope, &["openConversationId", "openCid", "conversationId"]);
            if dm_cid != cid {
                return Err(DtError::validation("单聊接收者与源消息会话不匹配，未执行回复"));
            }
            let content = json!({ "content": crate::dingtalk::mcp::sanitize_text(text), "referenceOpenMessageId": message_id,
                "replyMsgType": "text", "srcMsgSendOpenDingTalkId": sender });
            let mut a = Map::new();
            a.insert("receiverOpenDingTalkId".into(), json!(d));
            a.insert("msgType".into(), json!("reply"));
            if o.ai_tag {
                a.insert("clawType".into(), json!(crate::dingtalk::mcp::claw_type()));
            }
            a.insert("content".into(), json!(chatmsg::sorted(content.as_object().cloned().unwrap()).to_string()));
            if let Some(k) = &o.uuid {
                a.insert("uuid".into(), json!(k));
            }
            Ok(Value::Object(a))
        }
        .await;
        let r = self
            .write(meta, "chat", "send_personal_message", args)
            .await;
        self.after_send(r, opts.wait_delivery, None, o.uuid).await
    }

    /// 下载消息里的图片 / 视频 / 语音 / 文件到工作目录内（dws `+messages-resource-download`）。
    pub async fn download_resource(
        &self,
        resource_id: &str,
        o: DownloadResourceOptions,
    ) -> ApiResult {
        match self.download_resource_inner(resource_id, o).await {
            Ok(r) => r,
            Err(e) => ApiResult {
                tool: Some("im/get_resource_download_url".into()),
                ..ApiResult::err(&e)
            },
        }
    }

    async fn download_resource_inner(
        &self,
        resource_id: &str,
        o: DownloadResourceOptions,
    ) -> DtResult<ApiResult> {
        let rid = resource_id.trim();
        if rid.is_empty() {
            return Err(DtError::validation("resource_id 不能为空"));
        }
        let want = o.resource_type.map(|r| r.as_str().to_string()).unwrap_or_else(|| "mediaId".into());
        if !["mediaId", "fileId", "image", "file"].contains(&want.as_str()) {
            return Err(DtError::validation(
                "resource_type 只能是 mediaId / fileId / image / file",
            ));
        }
        let part = o.part_size.unwrap_or(0);
        if part != 0 && !(4096..=33_554_432).contains(&part) {
            return Err(DtError::validation("part_size 必须为 0 或 4096-33554432"));
        }
        if part == 0 && (o.retries.is_some() || o.retry_delay_ms.is_some()) {
            return Err(DtError::validation(
                "retries / retry_delay_ms 只能和 part_size 一起使用",
            ));
        }
        let output = o.output.clone().unwrap_or_else(|| ".".into());
        files::validate_output(&output)?;
        let mid = o.message_id.clone().filter(|m| !m.trim().is_empty());
        if mid.is_none() && want != "fileId" {
            return Err(DtError::validation(
                "下载媒体需要 message_id；独立文件请用 resource_type=fileId",
            ));
        }
        let (mut ty, mut cid) = (want.clone(), o.conversation_id.clone().unwrap_or_default());
        if let Some(m) = &mid {
            let msg = chat::exact_message(self.caller(), o.conversation_id.as_deref(), m).await?;
            cid = chat::conversation_id_of(&msg);
            let hits: Vec<Value> = chatmsg::resources(&msg)
                .into_iter()
                .filter(|r| r["resourceId"] == rid)
                .collect();
            let e = match hits.len() {
                1 => &hits[0],
                0 => {
                    return Err(DtError::validation(
                        "请求的资源不属于指定消息，或缺少可验证的资源元数据",
                    ))
                }
                _ => return Err(DtError::validation("资源 ID 在消息中不唯一")),
            };
            let resolved = e["type"].as_str().unwrap_or_default().to_string();
            if want == "image" || want == "file" {
                if e["contentType"].as_str() != Some(want.as_str()) {
                    return Err(DtError::validation(format!("资源类型不是 {want}")));
                }
            } else if o.resource_type.is_some() && resolved != want {
                return Err(DtError::validation(format!(
                    "资源实际类型是 {resolved}，与 resource_type 不一致"
                )));
            }
            ty = resolved;
        }
        if !["mediaId", "fileId"].contains(&ty.as_str()) {
            return Err(DtError::validation("资源类型无法确定"));
        }
        let m = mid.clone().unwrap_or_default();
        if self.options().dry_run {
            return Ok(ApiResult {
                ok: true,
                dry_run: true,
                data: Some(
                    json!({ "resourceType": ty, "resourceId": rid, "messageId": m, "openConversationId": cid, "output": output, "overwrite": o.overwrite }),
                ),
                ..Default::default()
            });
        }
        let info = files::resource_download_info(self.caller(), &ty, rid, &m, &cid).await?;
        let dest = files::resolve_output_path(
            &self.options().cwd,
            &output,
            &info.url,
            o.overwrite,
            &info.preferred_name,
        )?;
        let size = if part > 0 {
            let ro = files::RangeOptions {
                part_size: part,
                retries: o.retries.unwrap_or(2).min(3),
                retry_delay_ms: o.retry_delay_ms.unwrap_or(200).min(10_000),
            };
            let (ty2, m2, c2) = (ty.clone(), m.clone(), cid.clone());
            files::download_ranged(info, &dest, o.overwrite, ro, || {
                files::resource_download_info(self.caller(), &ty2, rid, &m2, &c2)
            })
            .await?
        } else {
            files::download_atomically(&info, &dest, o.overwrite).await?
        };
        let local = files::rel_path(&self.options().cwd, &dest);
        self.log(json!({ "dir": "out", "action": "downloadResource", "to": { "resourceId": rid, "localPath": local } }));
        Ok(ApiResult {
            ok: true,
            data: Some(
                json!({ "messageId": m, "resourceId": rid, "resourceType": ty, "localPath": local, "sizeBytes": size, "messageVerified": mid.is_some() }),
            ),
            tool: Some(
                if ty == "fileId" {
                    "drive/download_file"
                } else {
                    "im/get_resource_download_url"
                }
                .into(),
            ),
            ..Default::default()
        })
    }

    /// 流式卡片（`im/create_and_send_card`；给了 content 时接着 `im/update_streaming_card`）。
    /// 目标支持 Group / OpenDingTalkId / UserId（UserId 会经通讯录换成 openDingTalkId）。
    pub async fn send_stream_card(&self, to: &Target, o: StreamCardOptions) -> ApiResult {
        let meta = || {
            let mut m = WriteMeta::new("sendStreamCard").to(to.to_json());
            if let Some(c) = &o.content {
                m = m.input(c);
            }
            m
        };
        let status = o.flow_status.unwrap_or(3);
        let prep = async {
            if !(1..=5).contains(&status) {
                return Err(DtError::validation("flow_status 必须在 1-5 之间"));
            }
            if o.flow_status.is_some() && o.content.is_none() {
                return Err(DtError::validation(
                    "flow_status 只有与 content 一起使用才有意义",
                ));
            }
            let mut a = Map::new();
            let t = match to {
                Target::Group(g) => ResolvedTarget::Group(g.clone()),
                Target::OpenDingTalkId(d) => ResolvedTarget::OpenDingTalkId(d.clone()),
                Target::UserId(u) => ResolvedTarget::OpenDingTalkId(
                    resolver::open_id_of_user_id(self.caller(), u).await?,
                ),
                _ => chat::resolve_target_open_id(self.caller(), to).await?,
            };
            let mentions = !o.at_open_dingtalk_ids.is_empty() || o.at_all;
            match &t {
                ResolvedTarget::Group(g) => {
                    a.insert("openConversationId".into(), json!(g));
                    if !o.at_open_dingtalk_ids.is_empty() {
                        a.insert("atOpenDingTalkIds".into(), json!(o.at_open_dingtalk_ids));
                    }
                    if o.at_all {
                        a.insert("atAll".into(), json!(true));
                    }
                }
                ResolvedTarget::OpenDingTalkId(d) | ResolvedTarget::UserId(d) => {
                    if mentions {
                        return Err(DtError::validation("@ 只支持群聊卡片"));
                    }
                    a.insert("receiverOpenDingTalkId".into(), json!(d));
                }
            }
            Ok((Value::Object(a), mentions))
        }
        .await;
        let (args, mentions) = match prep {
            Ok(x) => x,
            Err(e) => {
                return self
                    .write(meta(), "im", "create_and_send_card", Err(e))
                    .await
            }
        };
        let created = self
            .write(meta(), "im", "create_and_send_card", Ok(args))
            .await;
        if !created.ok || created.dry_run {
            return created;
        }
        let cdata = created.data.clone().unwrap_or(Value::Null);
        let biz = find_card_string(&cdata, &["bizId", "bizID", "biz_id"], 0)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let mid = find_send_string(&cdata, &["openMessageId", "messageId", "msgId"], 0);
        let cid = find_send_string(
            &cdata,
            &["openConversationId", "conversationId", "openCid"],
            0,
        );
        let mut receipt = json!({
            "contractVersion": "im.streaming-card.v1", "ok": true,
            "cardRef": { "bizId": biz, "openMessageId": mid, "openConversationId": cid },
            "referencePairAvailable": !biz.is_empty() && mid.is_some() && cid.is_some(),
            "created": cdata,
        });
        if biz.is_empty() {
            return ApiResult {
                ok: false,
                error: Some("卡片已创建，但服务端没有返回 bizId，无法后续更新".into()),
                data: Some(receipt),
                ..created
            };
        }
        let Some(content) = o.content.clone() else {
            return ApiResult {
                data: Some(receipt),
                ..created
            };
        };
        let at_tag = find_card_string(&cdata, &["atTag"], 0).unwrap_or_default();
        if mentions && at_tag.is_empty() {
            return ApiResult {
                ok: false,
                error: Some(format!(
                    "卡片已创建（bizId={biz}），但服务端没有返回 atTag，未执行自动更新"
                )),
                data: Some(receipt),
                ..created
            };
        }
        let u = self
            .update_stream_card(&biz, &format!("{at_tag}{content}"), status)
            .await;
        receipt["bizId"] = json!(biz);
        receipt["flowStatus"] = json!(status);
        receipt["updated"] = u.data.clone().unwrap_or(Value::Null);
        receipt["updateAccepted"] = json!(u.ok);
        receipt["updateVerified"] = u
            .data
            .as_ref()
            .and_then(|d| d.get("verified"))
            .cloned()
            .unwrap_or(json!(false));
        ApiResult {
            ok: u.ok,
            error: u
                .error
                .map(|e| format!("卡片已创建（bizId={biz}），但自动更新结果不可信：{e}")),
            data: Some(receipt),
            ..created
        }
    }

    /// 更新流式卡片内容（`im/update_streaming_card`）。flow_status：1 处理中 / 2 输入中 / 3 完成 / 4 执行中 / 5 错误。
    pub async fn update_stream_card(
        &self,
        biz_id: &str,
        content: &str,
        flow_status: u8,
    ) -> ApiResult {
        let biz = biz_id.trim();
        let placeholder = [
            "bizid",
            "biz-id",
            "your-biz-id",
            "your_biz_id",
            "<bizid>",
            "<biz-id>",
            "<your-biz-id>",
            "{bizid}",
            "{biz-id}",
            "${bizid}",
            "${biz-id}",
        ];
        let args = if biz.is_empty()
            || biz.chars().any(|c| c.is_control() || c.is_whitespace())
            || placeholder.contains(&biz.to_lowercase().as_str())
        {
            Err(DtError::validation("biz_id 无效"))
        } else if !(1..=5).contains(&flow_status) {
            Err(DtError::validation("flow_status 必须在 1-5 之间"))
        } else {
            Ok(json!({ "bizId": biz, "msgContent": content, "flowStatus": flow_status }))
        };
        let mut r = self
            .write(
                WriteMeta::new("updateStreamCard").input(content),
                "im",
                "update_streaming_card",
                args,
            )
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        match verify_card_update(biz, &data) {
            Ok((verified, ev)) => {
                let mut d = data.as_object().cloned().unwrap_or_default();
                d.insert("contractVersion".into(), json!("im.streaming-card.v1"));
                d.insert("cardRef".into(), json!({ "bizId": biz }));
                d.insert("accepted".into(), json!(true));
                d.insert("verified".into(), json!(verified));
                d.insert("verificationEvidence".into(), json!(ev));
                if !verified {
                    d.insert("warning".into(), json!("服务端已接受卡片更新请求，但未返回可独立证明内容已更新的字段；不要重复执行相同更新"));
                }
                r.data = Some(Value::Object(d));
            }
            Err(e) => {
                r.ok = false;
                r.error = Some(e.to_string());
            }
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_and_cards() {
        let r = send_receipt(&json!({ "result": { "openTaskId": "t1" } }));
        assert_eq!(r["openTaskId"], "t1");
        assert_eq!(r["readyForMessageActions"], false);
        let r =
            send_receipt(&json!({ "data": { "openMessageId": "m", "openConversationId": "c" } }));
        assert_eq!(r["readyForMessageActions"], true);
        assert_eq!(
            find_card_string(
                &json!({ "result": "{\"card\":{\"bizId\":\"b1\"}}" }),
                &["bizId"],
                0
            )
            .as_deref(),
            Some("b1")
        );
        assert_eq!(
            verify_card_update("b", &json!({ "success": true })).unwrap(),
            (false, "success=true".into())
        );
        assert!(
            verify_card_update(
                "b",
                &json!({ "success": true, "result": { "updated": true } })
            )
            .unwrap()
            .0
        );
        assert!(verify_card_update("b", &json!({ "result": { "bizId": "x" } })).is_err());
        assert!(verify_card_update("b", &json!({ "success": false })).is_err());
        assert!(verify_card_update("b", &json!({})).is_err());
    }
}
